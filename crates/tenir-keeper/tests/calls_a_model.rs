// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A task or an agent that calls a model of the platform is proven only once
//! the door in front of models can answer it, and says what it waits for until
//! then. Nothing here runs on a cluster.

use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use k8s_openapi::api::batch::v1::Job;
use tempfile::TempDir;
use tenir_cluster::for_models::{Seen, Served, There};
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost, NewChange};
use tenir_keeper::checks::scenario::{ScenarioOutcome, ScenarioPlan, Scenarios};
use tenir_keeper::declare::Declaration;
use tenir_keeper::execute::{Checker, platform_files};
use tenir_keeper::model::place;
use tenir_keeper::plan::{ForModels, Inputs, plan};
use tenir_keeper::proving::ProofStep;
use tenir_keeper::reaches::{CANNOT_RUN, WAITS};
use tenir_keeper::trial::{Progress, ProofRun, Trials, Wrap};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::agent::Caller;
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::model::{ModelPhase, RetiredModel};
use tenir_record::platform::{Component, Placed, PlacedAgent, Platform};
use tenir_record::values::{Date, WorkloadRef};
use tenir_record::{Name, Snapshot};

const TASK: &str = "growth/answers-eval";
const AGENT: &str = "support/triage";
const MODEL_FILE: &str = "workloads/growth/answers/workload.yaml";
const TASK_FILE: &str = "workloads/growth/answers-eval/workload.yaml";

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn workload(name: &str) -> WorkloadRef {
    WorkloadRef::parse(name).unwrap()
}

/// What the cluster says now of what the door in front of models needs.
#[derive(Clone, Default)]
struct Cluster(Arc<Mutex<Now>>);

#[derive(Default)]
struct Now {
    /// The applications that are not at the head.
    behind: Vec<&'static str>,
    /// Those that are, and are not healthy.
    rolling: Vec<&'static str>,
    /// The applications that are not there.
    missing: Vec<&'static str>,
    /// A pod of the door has the routes from before.
    door_lags: bool,
}

impl Cluster {
    fn is(&self, now: Now) {
        *self.0.lock().unwrap() = now;
    }
}

impl GitOpsEngine for Cluster {
    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        let now = self.0.lock().unwrap();
        let name = app.name.as_str();
        if now.missing.contains(&name) {
            return Err(tenir_cluster::Error::Missing(format!("no {name}")));
        }
        Ok(Applied {
            synced: !now.behind.contains(&name),
            healthy: !now.rolling.contains(&name),
            revision: Some(revision.to_owned()),
            message: None,
        })
    }
}

impl Checker for Cluster {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, _: &Step) -> Vec<CheckRecord> {
        Vec::new()
    }

    async fn door_holds(&self, _: &Name, _: &Component, _: &Pack, _: &str) -> Option<CheckRecord> {
        let lags = self.0.lock().unwrap().door_lags;
        Some(CheckRecord {
            name: "routes".into(),
            result: if lags {
                CheckResult::Failed
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: "door-7d9f-x2x4q answered 404".into(),
        })
    }
}

/// Counts the scenarios that ran, each without an outcome.
#[derive(Default)]
struct Ran(Mutex<usize>);

impl Scenarios for Ran {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        *self.0.lock().unwrap() += 1;
        Box::pin(async {
            ScenarioOutcome {
                scenario: plan.scenario.clone(),
                runs: Vec::new(),
                required: plan.required,
                started: now(),
                finished: now(),
                failed: Some("this stand-in runs nothing".into()),
            }
        })
    }
}

/// Starts the proof of an agent, and counts the Jobs.
#[derive(Default)]
struct Proofs(Mutex<usize>);

type Later<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

impl Trials for Proofs {
    fn wrap<'a>(&'a self, _: &'a str, _: &'a str, _: &'a Snapshot, _: &'a Name) -> Later<'a, Wrap> {
        Box::pin(async { Wrap::Running })
    }

    fn clean_wrap<'a>(&'a self, _: &'a str) -> Later<'a, ()> {
        Box::pin(async {})
    }

    fn advance<'a>(
        &'a self,
        _: &'a Declaration,
        _: &'a Snapshot,
        _: &'a Name,
    ) -> Later<'a, Progress> {
        Box::pin(async { Progress::Running })
    }

    fn clean<'a>(&'a self, _: &'a Declaration) -> Later<'a, ()> {
        Box::pin(async {})
    }

    fn runs_proofs(&self) -> bool {
        true
    }

    fn agent_trial_guard<'a>(&'a self, _: &'a Name) -> Later<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn agent_proof<'a>(
        &'a self,
        _: &'a WorkloadRef,
        _: &'a Name,
        _: &'a str,
    ) -> Later<'a, Option<ProofRun>> {
        let runs = *self.0.lock().unwrap() > 0;
        let run = if runs {
            ProofRun::Running
        } else {
            ProofRun::NotStarted
        };
        Box::pin(async { Some(run) })
    }

    fn start_agent_proof<'a>(&'a self, _: &'a Job, _: &'a str) -> Later<'a, Result<(), String>> {
        *self.0.lock().unwrap() += 1;
        Box::pin(async { Ok(()) })
    }
}

fn packs() -> Index {
    static PACKS: OnceLock<Index> = OnceLock::new();
    PACKS.get_or_init(|| Index::builtin().unwrap()).clone()
}

fn inputs() -> Inputs {
    Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.9.0".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: None,
        gitops_present: false,
        today: None,
        also: vec!["tenir".into()],
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: Some(ForModels::Read(Box::new(Seen {
            cert_manager: There::Nothing,
            kserve: There::Nothing,
            keda: There::Nothing,
            scaled: Served::default(),
            router_kinds: Vec::new(),
            default_storage_class: Some("standard".into()),
            no_application: Vec::new(),
            unpinned: Vec::new(),
            namespaces: Vec::new(),
            served: Served::Read(Vec::new()),
        }))),
    }
}

fn with(record: &Snapshot, files: &[(&str, Option<String>)]) -> Snapshot {
    let mut all = record.files.clone();
    for (path, text) in files {
        match text {
            Some(text) => all.insert((*path).to_owned(), text.clone().into_bytes()),
            None => all.remove(*path),
        };
    }
    let (record, errors) = Snapshot::from_files(all);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

const DIGEST: &str = "sha256:9f2c1b7e4a3d5f6081726354a5b6c7d8e9f0a1b2c3d4e5f60718293a4b5c6d7e";

/// The task and the agent that call `growth/answers`, accepted, with a
/// scenario each. The model serves both on the platform, and the task is
/// placed there.
fn record(edit: impl Fn(&mut Platform)) -> Snapshot {
    let trees = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees");
    let read = |name: &str| {
        let (tree, errors) = Snapshot::from_dir(&trees.join(name)).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        tree
    };
    let tree = with(
        &read("models-with-volumes"),
        &[
            (
                TASK_FILE,
                Some(format!(
                    "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/agents/answers-eval@{DIGEST}\nreach: {{ models: [growth/answers] }}\nrun: {{ finishWithin: 10m }}\nallocation: {{ cpu: \"1\", memory: 2Gi, atOnce: 1 }}\npass: 1 of 1\n"
                )),
            ),
            (
                "workloads/growth/answers-eval/scenarios/asks/scenario.yaml",
                Some(
                    "kind: Scenario\nversion: v1alpha1\ngoal: Ask it\ncheck: { exitCode: 0 }\n"
                        .into(),
                ),
            ),
        ],
    );
    let inputs = inputs();
    let mut platform = tree.platforms[&lab()].clone();
    let planned = plan(&tree, &lab(), &packs(), &inputs).components;
    platform.components = planned.into_iter().map(|p| p.component).collect();
    let mut model = read("models-serving").platforms[&lab()].models[0].clone();
    model.volume_size = tree.charters[&lab()].volume_size(&model.versions);
    platform.models = vec![model];
    let placed: Placed = serde_json::from_value(serde_json::json!({
        "workload": TASK,
        "image": format!("ghcr.io/acme/agents/answers-eval:wrap-2-2@{DIGEST}"),
        "original": format!("ghcr.io/acme/agents/answers-eval@{DIGEST}"),
        "command": ["python3"],
        "finishWithin": "10m",
        "allocation": { "cpu": "1", "memory": "2Gi", "atOnce": 1 },
        "reach": { "models": ["growth/answers"] },
    }))
    .unwrap();
    platform.workloads = vec![placed];
    edit(&mut platform);
    of(&tree, &platform)
}

/// `record` with its cluster's folder as `platform` renders it.
fn of(record: &Snapshot, platform: &Platform) -> Snapshot {
    let files = platform_files(record, &lab(), &packs(), platform).unwrap();
    let mut all = record.files.clone();
    for (path, bytes) in files {
        match bytes {
            Some(bytes) => all.insert(path, bytes),
            None => all.remove(&path),
        };
    }
    let (record, errors) = Snapshot::from_files(all);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

struct World {
    _dir: TempDir,
    cluster: Cluster,
    ran: Arc<Ran>,
    keeper: Keeper<LocalHost, GitDir, Cluster, Cluster>,
}

impl World {
    fn of(record: &Snapshot) -> Self {
        let dir = TempDir::new().unwrap();
        let files = record.files.iter();
        let files: Files = files.map(|(p, b)| (p.clone(), Some(b.clone()))).collect();
        let identity = Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        };
        let gate = Box::new(|_: &tenir_githost::local::GateInput<'_>| Gate::Pending);
        let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity, gate).unwrap();
        let source = GitDir(host.repository().to_owned());
        let (cluster, ran) = (Cluster::default(), Arc::new(Ran::default()));
        let keeper = Keeper::new(lab(), host, source, packs())
            .with(cluster.clone(), cluster.clone(), inputs())
            .with_scenarios(ran.clone());
        Self {
            _dir: dir,
            cluster,
            ran,
            keeper,
        }
    }

    fn ran(&self) -> usize {
        *self.ran.0.lock().unwrap()
    }

    /// What `tenir status` says of the task.
    fn says(&self) -> String {
        let views = self.keeper.last_views().unwrap().workloads;
        let task = views.iter().find(|v| v.workload == TASK);
        task.unwrap().because.clone()
    }

    /// A tick after which the task's proof waits for `what`, and says so once.
    async fn waits(&self, what: &str) -> Status {
        let status = self.keeper.tick().await;
        let said = self.says();
        assert!(said.contains(what), "{said}\n{status:?}");
        let waits = said.matches(WAITS).count() + said.matches(CANNOT_RUN).count();
        assert_eq!(waits, 1, "{said}");
        assert_eq!(self.ran(), 0, "no scenario ran: {status:?}");
        status
    }
}

/// What the door in front of models needs, one after the other, with what the
/// status says until it is there.
fn door_needs() -> Vec<(Now, &'static str)> {
    vec![
        (
            Now {
                missing: vec!["tenir-serving"],
                ..Now::default()
            },
            "until Argo CD has applied `tenir-serving`",
        ),
        (
            Now {
                behind: vec!["tenir-serving"],
                ..Now::default()
            },
            "until Argo CD has applied `tenir-serving`",
        ),
        (
            Now {
                rolling: vec!["tenir-serving"],
                ..Now::default()
            },
            "until Argo CD finds `tenir-serving`, which has the door in front of models, healthy",
        ),
        (
            Now {
                behind: vec!["tenir-models"],
                ..Now::default()
            },
            "until Argo CD has applied `tenir-models`",
        ),
        (
            Now {
                door_lags: true,
                ..Now::default()
            },
            "until every pod of the door in front of models has the routes that list it",
        ),
    ]
}

/// A model that is unhealthy is none of the door's.
fn door_answers() -> Now {
    Now {
        rolling: vec!["tenir-models"],
        ..Now::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proof_of_a_task_waits_for_the_door_in_front_of_models() {
    let world = World::of(&record(|_| ()));
    for (now, what) in door_needs() {
        world.cluster.is(now);
        let status = world.waits(what).await;
        let Status::Applying { why, .. } = &status else {
            panic!("{status:?}")
        };
        assert!(why.starts_with(TASK) && why.contains(what), "{why}");
    }
    world.cluster.is(door_answers());
    let status = world.keeper.tick().await;
    assert_eq!(world.ran(), 1, "{status:?}");
    let said = world.says();
    assert!(!said.contains(WAITS), "{said}");
}

/// A task that calls no model waits for none of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_of_a_task_that_calls_no_model_waits_for_no_door() {
    let record = record(|p| p.workloads[0].reach.models.clear());
    let file = format!(
        "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/agents/answers-eval@{DIGEST}\nrun: {{ finishWithin: 10m }}\nallocation: {{ cpu: \"1\", memory: 2Gi, atOnce: 1 }}\npass: 1 of 1\n"
    );
    let world = World::of(&with(&record, &[(TASK_FILE, Some(file))]));
    world.cluster.is(Now {
        behind: vec!["tenir-serving", "tenir-models"],
        door_lags: true,
        ..Now::default()
    });
    let status = world.keeper.tick().await;
    assert_eq!(world.ran(), 1, "{status:?}");
}

fn drop_caller(platform: &mut Platform, name: &str) {
    let caller = Caller::Workload(workload(name));
    platform.models[0].callers.retain(|c| *c != caller);
}

/// The model's callers follow its file in a change of their own, and the model
/// may not serve yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_waits_until_the_model_serves_and_lists_its_caller() {
    let world = World::of(&record(|p| drop_caller(p, TASK)));
    world
        .waits("until Tenir has written it into the callers of the model growth/answers on lab")
        .await;

    // Somebody closes that change: only a person can end this wait.
    let main = &world.keeper;
    let record = record(|p| drop_caller(p, TASK));
    let file = &record.workloads[&workload("growth/answers")].workload;
    let change = NewChange {
        branch: place::branch(&main.branch_prefix, &workload("growth/answers"), file),
        title: "Follow the callers of growth/answers on lab".into(),
        body: "Its callers.".into(),
        files: Files::from([("aside.md".to_owned(), Some(b"Aside.\n".to_vec()))]),
    };
    let change = main.host.open_change(change).await.unwrap();
    world
        .waits("until Tenir has written it into the callers")
        .await;
    main.host.close(&change).unwrap();
    world
        .waits(&format!(
            "{CANNOT_RUN}: #{}, which writes the callers of the model growth/answers into the platform, was closed without a merge: reopen it, or remove growth/answers from reach.models",
            change.number
        ))
        .await;

    let world = World::of(&self::record(|p| {
        let version = &mut p.models[0].versions[0];
        (version.phase, version.weight) = (ModelPhase::Proving, 0);
    }));
    world.waits("until the model growth/answers serves").await;
}

/// A wait that nothing ends by itself says who ends it.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_no_wait_ends_says_what_to_change() {
    let accepted = record(|_| ());
    let file = String::from_utf8(accepted.files[MODEL_FILE].clone()).unwrap();
    let without = file.replace("growth/answers-eval, ", "");
    assert_ne!(file, without);
    let world = World::of(&with(&accepted, &[(MODEL_FILE, Some(without))]));
    let status = world
        .waits("its proof cannot run: the model growth/answers does not list growth/answers-eval among its callers: team growth adds growth/answers-eval under serve.callers in workloads/growth/answers/workload.yaml, or remove growth/answers from reach.models in workloads/growth/answers-eval/workload.yaml")
        .await;
    assert!(!matches!(status, Status::Applying { .. }), "{status:?}");

    let model = accepted.files.keys();
    let model: Vec<&str> = model
        .map(String::as_str)
        .filter(|p| p.starts_with("workloads/growth/answers/"))
        .collect();
    let mut gone: Vec<_> = model.into_iter().map(|path| (path, None)).collect();
    // Another model is accepted, so what models run on stays.
    let other = file.replace("name: answers", "name: drafts");
    gone.push(("workloads/growth/drafts/workload.yaml", Some(other)));
    let world = World::of(&with(&accepted, &gone));
    world
        .waits("its proof cannot run: it calls the model growth/answers, which the record does not hold: remove growth/answers from reach.models")
        .await;

    let retired = record(|p| {
        let model = p.models.remove(0);
        p.retired_models = vec![RetiredModel {
            team: model.team,
            name: model.name,
            callers: model.callers,
            retired: Date::parse(&jiff::Timestamp::now().strftime("%Y-%m-%d").to_string()).unwrap(),
        }];
    });
    let world = World::of(&with(&retired, &gone));
    world
        .waits("its proof cannot run: it calls the model growth/answers, which was retired on ")
        .await;
}

/// An agent's proof waits for the same, and one that runs is not held back.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_of_an_agent_waits_for_the_door_in_front_of_models() {
    let image = format!("ghcr.io/acme/agents/triage@{DIGEST}");
    let main = with(
        &record(|_| ()),
        &[
            (
                "workloads/support/triage/workload.yaml",
                Some(format!(
                    "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: support\nimage: {image}\nserve:\n  per: session\n  ready: /healthz\n  callers: [\"pod:helpdesk/web\"]\n  resumeWithin: 5s\n  answerWithin: 2m\n  suspendAfter: 10m\n  sessions: {{ max: 100, expireAfter: 7d }}\nreach: {{ models: [growth/answers] }}\npass: 4 of 5\nallocation: {{ cpu: 500m, memory: 1Gi, atOnce: 1 }}\n"
                )),
            ),
            (
                "workloads/support/triage/scenarios/asks/scenario.yaml",
                Some("kind: Scenario\nversion: v1alpha1\ngoal: Ask it\nruns: 5\nsteps:\n  - request: { method: GET, path: /ask }\n    check: { answer: { status: 200 } }\n".into()),
            ),
        ],
    );
    let platform = main.platforms[&lab()].clone();
    let file = &main.workloads[&workload(AGENT)].workload;
    let entry: PlacedAgent = serde_json::from_value(serde_json::json!({
        "workload": AGENT,
        "image": image,
        "serve": file.serve,
        "reach": file.reach,
        "allocation": file.allocation,
    }))
    .unwrap();
    let version = tenir_packs::render::version_name(&entry.image).unwrap();
    let world = World::of(&record(|_| ()));
    let proofs = Proofs::default();
    let prove = || {
        world
            .keeper
            .prove_agent_version(&main, &platform, &proofs, &entry, &version, "#7")
    };
    for (now, what) in door_needs() {
        world.cluster.is(now);
        world.keeper.tick().await;
        let step = prove().await.unwrap();
        let ProofStep::Waits(why) = &step else {
            panic!("{step:?}")
        };
        assert!(why.starts_with(WAITS) && why.contains(what), "{why}");
        assert_eq!(*proofs.0.lock().unwrap(), 0, "no Job started");
    }
    let mut unlisted = platform.clone();
    drop_caller(&mut unlisted, AGENT);
    world.cluster.is(door_answers());
    world.keeper.tick().await;
    let step = world
        .keeper
        .prove_agent_version(&main, &unlisted, &proofs, &entry, &version, "#7")
        .await
        .unwrap();
    assert!(
        matches!(&step, ProofStep::Waits(why) if why.contains("into the callers of the model growth/answers")),
        "{step:?}"
    );
    let step = prove().await.unwrap();
    assert!(matches!(step, ProofStep::Going(_)), "{step:?}");
    // A route that changes while it runs ends nothing.
    world.cluster.is(Now {
        door_lags: true,
        ..Now::default()
    });
    world.keeper.tick().await;
    let step = prove().await.unwrap();
    assert!(matches!(step, ProofStep::Going(_)), "{step:?}");
}
