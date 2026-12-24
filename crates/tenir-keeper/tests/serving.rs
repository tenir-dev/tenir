// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What only models need has an application of its own, so a step of it waits
//! for that one, and a step of anything else does not.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, ObjectRef, ObjectsApplied};
use tenir_engine::{Engine, Job, Limits, Output};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate};
use tenir_keeper::execute::{self, Checker, platform_files};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome, StepResult};
use tenir_record::platform::Component;
use tenir_record::{Name, Snapshot};

/// What Argo CD says of the application named here. It has applied every
/// other one.
#[derive(Clone, Default)]
struct Behind {
    app: &'static str,
    missing: bool,
    /// It is in sync, and something in it is not healthy.
    sick: bool,
    /// How many of the objects it is asked about it has still to delete.
    left: Option<usize>,
    /// Why its last sync failed for good.
    failed: Option<&'static str>,
    /// The objects it was asked about.
    asked: Arc<Mutex<Vec<ObjectRef>>>,
}

impl GitOpsEngine for Behind {
    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        let behind = app.name == self.app;
        if behind && self.missing {
            return Err(tenir_cluster::Error::Missing(format!(
                "application {}/{}",
                app.namespace, app.name
            )));
        }
        Ok(Applied {
            revision: Some(revision.to_owned()),
            synced: !behind || self.sick,
            healthy: !behind,
            message: behind.then(|| format!("{} is Degraded", app.name)),
        })
    }

    async fn objects_applied(
        &self,
        app: &AppRef,
        revision: &str,
        objects: &[ObjectRef],
    ) -> Result<ObjectsApplied, tenir_cluster::Error> {
        self.applied(app, revision).await?;
        *self.asked.lock().unwrap() = objects.to_vec();
        Ok(ObjectsApplied {
            left: self.left.map(|n| objects.iter().take(n).cloned().collect()),
            operation_failed: self.failed.map(str::to_owned),
            ..ObjectsApplied::default()
        })
    }
}

/// A step's own check, which passes or fails.
struct Checks {
    pass: bool,
}

impl Checker for Checks {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: step.id.to_string(),
            result: if self.pass {
                CheckResult::Passed
            } else {
                CheckResult::Failed
            },
            at: now(),
            evidence: "ready".into(),
        }]
    }
}

/// The platform's file, with `change` under way for `component`. A component
/// that the platform does not have comes with it.
fn under_way(component: &str, change: &str) -> Files {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let (record, errors) = Snapshot::from_dir(&root).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let lab = Name::new("lab").unwrap();
    let packs = Index::builtin().unwrap();
    let mut platform = record.platforms[&lab].clone();
    if platform.component(component).is_none() {
        let version = packs.get(component).unwrap().pin.version();
        platform.components.push(
            serde_json::from_value(serde_json::json!({
                "name": component,
                "pack": component,
                "version": version,
                "reason": "Models need it.",
            }))
            .unwrap(),
        );
    }
    let slot = platform
        .components
        .iter_mut()
        .find(|c| c.name.as_str() == component)
        .unwrap();
    let change: tenir_record::platform::InChange = serde_json::from_str(change).unwrap();
    let (entry, step) = (change.entry.clone(), change.step.clone());
    slot.change = Some(change);
    let mut files: Files = record
        .files
        .iter()
        .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
        .collect();
    files.extend(platform_files(&record, &lab, &packs, &platform).unwrap());
    let at = now();
    files.insert(
        format!("changelog/lab/{entry}.yaml"),
        Some(
            format!(
                "kind: ChangelogEntry\nversion: v1alpha1\nsummary: A change of {component}\nreason: Models need it.\n\
                 class: platform-install\nundo: revert\nrule: {{ field: authority.platform-install, authority: ask }}\n\
                 openedAt: {at}\nsteps:\n  - {{ id: {step}, summary: A step, startedAt: {at} }}\n"
            )
            .into_bytes(),
        ),
    );
    files.retain(|_, bytes| bytes.is_some());
    files
}

/// The files that a patch of a failed step was asked for with.
#[derive(Default)]
struct Asked(Mutex<Vec<String>>);

impl Engine for Asked {
    fn run<'a>(
        &'a self,
        job: &'a Job,
        _: Limits,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Output>, tenir_engine::Error>> + Send + 'a>>
    {
        if let Job::ProposePatch(input) = job {
            let files = input.files.iter().map(|(path, _)| path.clone());
            self.0.lock().unwrap().extend(files);
        }
        Box::pin(async { Ok(None) })
    }
}

/// The tick's status, and main's record once what it opened is merged.
async fn seen(files: &Files, engine: Behind) -> (Status, Snapshot) {
    let dir = TempDir::new().unwrap();
    let mut keeper = keeper(files, engine, Checks { pass: true }, dir.path());
    // A keeper that has just started gives a step for models its time again.
    keeper.apply_within = std::time::Duration::ZERO;
    let status = keeper.tick().await;
    if matches!(status, Status::Opened { .. }) {
        let merged = keeper.tick().await;
        assert!(matches!(merged, Status::Merged { .. }), "{merged:?}");
    }
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), "main").unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    (status, record)
}

async fn tick(files: &Files, engine: Behind) -> Status {
    ticked(files, engine, Checks { pass: true }).await.0
}

/// The tick's status, and the files that a patch was asked for with.
async fn ticked(files: &Files, engine: Behind, checks: Checks) -> (Status, Vec<String>) {
    let dir = TempDir::new().unwrap();
    let mut keeper = keeper(files, engine, checks, dir.path());
    let asked = Arc::new(Asked::default());
    keeper.engine = asked.clone();
    let status = keeper.tick().await;
    let files = asked.0.lock().unwrap().clone();
    (status, files)
}

/// A keeper over a record of `files`, whose pull requests the gate passes.
fn keeper(
    files: &Files,
    engine: Behind,
    checks: Checks,
    dir: &Path,
) -> Keeper<LocalHost, GitDir, Behind, Checks> {
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(
        dir,
        files,
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    keeper.with(engine, checks, inputs)
}

const INSTALLS: &str =
    r#"{"phase":"install","step":"cert-manager","entry":"install-cert-manager-v1-21-4"}"#;
const REMOVES: &str =
    r#"{"phase":"remove","step":"cert-manager","entry":"remove-cert-manager-v1-21-4"}"#;
/// The version of `component` that this release brings.
fn version_of(component: &str) -> String {
    let packs = Index::builtin().unwrap();
    packs.get(component).unwrap().pin.version().to_owned()
}

/// A removal that began longer ago than Argo CD has for it, on which ops have
/// given `answer`, when they were asked. `open` is a question without one.
fn stuck(component: &str, answer: Option<&str>) -> Files {
    stuck_in(&format!("remove-{component}-v1"), component, answer)
}

/// The same, with `entry` as its changelog entry.
fn stuck_in(entry: &str, component: &str, answer: Option<&str>) -> Files {
    let packs = Index::builtin().unwrap();
    let step = packs.get(component).unwrap().steps.remove[0].id.clone();
    let change = format!(r#"{{"phase":"remove","step":"{step}","entry":"{entry}"}}"#);
    let mut files = under_way(component, &change);
    let path = format!("changelog/lab/{entry}.yaml");
    let text = String::from_utf8(files[&path].clone().unwrap()).unwrap();
    let began = "2026-12-01T07:00:00Z";
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.starts_with("openedAt: ") {
            lines.push(format!("openedAt: {began}"));
        } else if line.starts_with("  - { id: ") {
            let ended = answer.map_or(String::new(), |_| {
                format!(", finishedAt: {began}, result: failed")
            });
            lines.push(format!(
                "  - {{ id: {step}, summary: A step, startedAt: {began}{ended} }}"
            ));
        } else {
            lines.push(line.to_owned());
        }
    }
    files.insert(path, Some((lines.join("\n") + "\n").into_bytes()));
    if let Some(answer) = answer {
        let version = version_of(component);
        let answer = match answer {
            "open" => String::new(),
            "taken back" => format!("withdrawn: {{ at: {began}, why: It is over. }}\n"),
            answer => format!("answer: {{ option: {answer}, by: ops-1, at: {began} }}\n"),
        };
        files.insert(
            format!("decisions/{entry}-{step}-check.yaml"),
            Some(
                format!(
                    "kind: Decision\nversion: v1alpha1\ncluster: lab\nowner: ops\n\
                     cause: check/{component}/{version}/{step}\nquestion: It is not gone.\noptions:\n\
                     \x20 - {{ id: retry, summary: Again., cost: None. }}\n\
                     \x20 - {{ id: wait, summary: Go on., cost: None. }}\n\
                     fallback: It goes on.\nopenedAt: {began}\n{answer}"
                )
                .into_bytes(),
            ),
        );
    }
    files
}

/// The question about a removal that takes too long, once it is on main.
async fn question(component: &str, engine: Behind) -> tenir_record::Decision {
    let (status, record) = seen(&stuck(component, None), engine).await;
    assert!(matches!(&status, Status::Opened { .. }), "{status:?}");
    let mut open = record.decisions.values().filter(|d| d.is_open());
    open.next().unwrap().clone()
}

/// A removal takes its component's files first, so Argo CD deletes it
/// whatever ops answer: the decision says that, and no answer of it keeps the
/// component, or a later install of it.
#[tokio::test]
async fn a_removal_that_takes_long_is_never_said_to_be_kept() {
    for (component, without) in [
        (
            "cert-manager",
            " Without cert-manager nobody's certificate is renewed, and each ends on its date. Its namespace and its kinds stay.",
        ),
        (
            "kserve",
            " Without KServe no model is started or changed, and an LLMInferenceService that is left does not go by itself: only KServe takes its finalizer off.",
        ),
        ("prometheus", ""),
        ("model-door", ""),
    ] {
        let engine = Behind {
            left: Some(1),
            ..behind("tenir-serving")
        };
        let decision = question(component, engine.clone()).await;
        let version = version_of(component);
        let first = engine.asked.lock().unwrap()[0].to_string();
        assert_eq!(
            decision.question,
            format!(
                "{component} {version} is not gone yet. Still on the cluster: {first}. Its files have left the record, so no answer keeps it.{without}"
            )
        );
        let options: Vec<(&str, &str, &str)> = decision
            .options
            .iter()
            .map(|o| (o.id.as_str(), o.summary.as_str(), o.cost.as_str()))
            .collect();
        let wait = format!(
            "Nothing else for models changes for as long as something holds the removal, such as a finalizer on an object that is left. Only a new install brings {component} back."
        );
        assert_eq!(
            options,
            [
                (
                    "retry",
                    "Ask again if it is not over in 0 minutes.",
                    "Until then nothing else for models changes."
                ),
                ("wait", "Go on without asking again.", wait.as_str()),
            ]
        );
        assert_eq!(
            decision.fallback,
            format!(
                "What models run on waits as after wait, and Tenir takes the question back once the removal is over. Only a new install brings {component} back."
            )
        );
    }
    // The door's own objects may be gone while its routes are not.
    let decision = question("model-door", behind("tenir-models")).await;
    let version = version_of("model-door");
    assert_eq!(
        decision.question,
        format!(
            "The removal of model-door {version} ends once Argo CD has deleted its routes, and the application tenir-models, which has them, is not in sync: tenir-models is Degraded. Its files have left the record, so no answer keeps it."
        )
    );
    // One whose files stay until its removal has ended is kept as it was.
    let decision = question("ax", behind("tenir-system")).await;
    assert_eq!(decision.fallback, "ax stays as it is.");
}

/// The question names what is left of the component alone, without what its
/// pack keeps; and where nothing is left, or Argo CD does not say, it says
/// what is wrong instead.
#[tokio::test]
async fn the_question_says_what_is_so_of_a_removal_that_takes_long() {
    let what = format!("cert-manager {}", version_of("cert-manager"));
    let starts = |decision: &tenir_record::Decision| {
        let (state, _) = decision
            .question
            .split_once(" Its files have left")
            .unwrap();
        state.to_owned()
    };
    let engine = Behind {
        left: Some(7),
        ..behind("tenir-serving")
    };
    let decision = question("cert-manager", engine.clone()).await;
    let asked = engine.asked.lock().unwrap().clone();
    let named: Vec<String> = asked.iter().take(5).map(ToString::to_string).collect();
    assert_eq!(
        starts(&decision),
        format!(
            "{what} is not gone yet. Still on the cluster: {} and 2 more.",
            named.join(", ")
        )
    );
    // It is asked about every object of its files but its namespace, which
    // its pack keeps.
    let brought: Vec<serde_json::Value> = {
        // Its last step has the files of all of them.
        let packs = Index::builtin().unwrap();
        let steps = &packs.get("cert-manager").unwrap().steps.install;
        let step = &steps.last().unwrap().id;
        let files = under_way(
            "cert-manager",
            &INSTALLS.replace("\"step\":\"cert-manager\"", &format!("\"step\":\"{step}\"")),
        );
        let its = files
            .iter()
            .filter(|(path, _)| path.starts_with("platform/lab/serving/cert-manager/"));
        its.flat_map(|(_, bytes)| {
            let text = String::from_utf8(bytes.clone().unwrap()).unwrap();
            serde_saphyr::from_multiple::<serde_json::Value>(&text).unwrap()
        })
        .collect()
    };
    let stays = |kind: &str| kind == "Namespace";
    let kinds = |stay: bool| {
        let of = |o: &serde_json::Value| o["kind"].as_str().map(str::to_owned);
        let found = brought.iter().filter_map(of);
        found.filter(|k| stays(k) == stay).collect::<Vec<_>>()
    };
    assert_eq!(kinds(true).len(), 1);
    let mut asked: Vec<String> = asked.into_iter().map(|o| o.kind).collect();
    let mut leaves = kinds(false);
    asked.sort();
    leaves.sort();
    assert_eq!(asked, leaves);

    let why = "tenir-serving is Degraded";
    for (engine, state) in [
        (
            Behind {
                left: Some(0),
                ..behind("tenir-serving")
            },
            format!(
                "Nothing of {what} is left that Argo CD deletes, but the removal ends only once the application tenir-serving is in sync: {why}."
            ),
        ),
        (
            behind("tenir-serving"),
            format!(
                "The removal of {what} is not over, and Argo CD does not say what is left of it: {why}."
            ),
        ),
        (
            Behind {
                left: Some(0),
                failed: Some("one object was not applied"),
                ..behind("tenir-serving")
            },
            format!(
                "Nothing of {what} is left that Argo CD deletes, but the removal ends only once the application tenir-serving is in sync. Argo CD's sync failed: one object was not applied. It does not try the same commit again: it tries the next one on main, or this one once ops sync tenir-serving in Argo CD."
            ),
        ),
        (
            Behind {
                missing: true,
                ..behind("tenir-serving")
            },
            format!(
                "Argo CD has no application tenir-serving, so nothing deletes what {what} brought. The application tenir-system brings that one back: look at it first."
            ),
        ),
    ] {
        assert_eq!(starts(&question("cert-manager", engine).await), state);
    }
}

/// How the entry `id` of `record` ended, and the results of its tries.
fn ended(record: &Snapshot, id: &str) -> (Option<Outcome>, Vec<Option<StepResult>>) {
    let mut entries = record.changelog.iter();
    let (_, entry) = entries
        .find(|((_, found), _)| found.as_str() == id)
        .unwrap();
    let results = entry.steps.iter().map(|s| s.result).collect();
    (entry.outcome, results)
}

/// After `wait` the keeper waits as long as it takes, and asks nobody
/// again; after `retry` it gives Argo CD its time once more. Once all is
/// gone, the removal ends, and its last try says so.
#[tokio::test]
async fn a_removal_that_ops_let_go_on_ends_when_all_is_gone() {
    const ENTRY: &str = "remove-cert-manager-v1";
    let files = stuck("cert-manager", Some("wait"));
    let (status, record) = seen(&files, behind("tenir-serving")).await;
    assert!(
        matches!(&status, Status::Applying { why, .. } if why.contains("tenir-serving")),
        "{status:?}"
    );
    assert!(record.decisions.values().all(|d| !d.is_open()));

    let (status, record) = seen(&files, behind("none")).await;
    assert!(matches!(&status, Status::Opened { .. }), "{status:?}");
    let tries = vec![Some(StepResult::Failed), Some(StepResult::Passed)];
    assert_eq!(ended(&record, ENTRY), (Some(Outcome::Done), tries));
    let lab = Name::new("lab").unwrap();
    assert!(record.platforms[&lab].component("cert-manager").is_none());

    let files = stuck("cert-manager", Some("retry"));
    let (status, record) = seen(&files, behind("tenir-serving")).await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.ends_with("try 2")),
        "{status:?}"
    );
    assert_eq!(ended(&record, ENTRY).1.last(), Some(&None));
}

/// `wait` is about one removal: it keeps no later install of the same version
/// out, and a second removal that takes too long asks its own question.
#[tokio::test]
async fn letting_one_removal_go_on_says_nothing_of_the_next_install_or_removal() {
    let first = stuck("cert-manager", Some("wait"));
    let (_, record) = seen(&first, behind("none")).await;
    let lab = Name::new("lab").unwrap();
    let version = version_of("cert-manager");
    let answered = |record: &Snapshot| record.decisions.values().any(|d| d.answer.is_some());
    assert!(answered(&record));
    assert!(!execute::left(&record, &lab, "cert-manager", &version));

    let mut second = stuck_in("remove-cert-manager-v1-2", "cert-manager", None);
    for (path, bytes) in &record.files {
        if path.contains("remove-cert-manager-v1") {
            second.insert(path.clone(), Some(bytes.clone()));
        }
    }
    let (status, record) = seen(&second, behind("tenir-serving")).await;
    assert!(matches!(&status, Status::Opened { .. }), "{status:?}");
    assert!(answered(&record));
    let open = record.decisions.iter().filter(|(_, d)| d.is_open());
    let open: Vec<&str> = open.map(|(id, _)| id.as_str()).collect();
    assert_eq!(open, ["remove-cert-manager-v1-2-cert-manager-check"]);
}

/// A removal that ends while its question is open takes the question back,
/// and ends by itself. While Argo CD looks at the commit that does so, nobody
/// is asked again.
#[tokio::test]
async fn a_question_about_a_removal_that_is_over_is_taken_back() {
    let files = stuck("cert-manager", Some("open"));
    let (status, record) = seen(&files, behind("tenir-serving")).await;
    assert!(matches!(&status, Status::HeldBack { .. }), "{status:?}");
    assert!(record.decisions.values().any(|d| d.is_open()));

    let (status, record) = seen(&files, behind("none")).await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.ends_with("the removal of cert-manager is over")),
        "{status:?}"
    );
    assert!(record.decisions.values().all(|d| !d.is_open()));

    let files: Files = record
        .files
        .iter()
        .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
        .collect();
    let status = tick(&files, behind("tenir-serving")).await;
    assert!(matches!(&status, Status::Applying { .. }), "{status:?}");
    // Where it does not end after all, it is tried again, and so ops are
    // asked again.
    let long_ago = stuck("cert-manager", Some("taken back"));
    let dir = TempDir::new().unwrap();
    let engine = behind("tenir-serving");
    let keeper = keeper(&long_ago, engine, Checks { pass: true }, dir.path());
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.ends_with("try 2")),
        "{status:?}"
    );
    let opened = std::fs::read_to_string(dir.path().join("pulls/1.json")).unwrap();
    let words = "Tenir took back its question about the cert-manager step, since the removal of cert-manager was over. Argo CD does not have it in sync now, so the step has its time again, and then Tenir asks again.";
    assert!(opened.contains(words), "{opened}");
    // Otherwise it ends, however long ago that was.
    for files in [files, long_ago] {
        let (_, record) = seen(&files, behind("none")).await;
        let tries = vec![Some(StepResult::Failed), Some(StepResult::Passed)];
        assert_eq!(
            ended(&record, "remove-cert-manager-v1"),
            (Some(Outcome::Done), tries)
        );
    }
}

/// All of a component is gone once its application is in sync: that another
/// component of it is not healthy holds an install, and no removal.
#[tokio::test]
async fn a_removal_does_not_wait_for_the_health_of_the_others() {
    let sick = || Behind {
        sick: true,
        ..behind("tenir-serving")
    };
    let status = tick(&under_way("cert-manager", INSTALLS), sick()).await;
    assert!(matches!(&status, Status::Applying { .. }), "{status:?}");
    let (_, record) = seen(&under_way("cert-manager", REMOVES), sick()).await;
    let (outcome, _) = ended(&record, "remove-cert-manager-v1-21-4");
    assert_eq!(outcome, Some(Outcome::Done));
}

const POOL: &str = r#"{"phase":"install","step":"pool","entry":"install-tenir-workers-v1-0-1"}"#;

fn behind(app: &'static str) -> Behind {
    Behind {
        app,
        ..Behind::default()
    }
}

/// An install's step and a removal's end once `tenir-serving` has applied
/// them, whatever `tenir-system` does; and the platform's own step the other
/// way round.
#[tokio::test]
async fn a_step_waits_for_the_application_of_its_own_tree() {
    for (component, change, own, other) in [
        ("cert-manager", INSTALLS, "tenir-serving", "tenir-system"),
        ("cert-manager", REMOVES, "tenir-serving", "tenir-system"),
        ("tenir-workers", POOL, "tenir-system", "tenir-serving"),
    ] {
        let files = under_way(component, change);
        let waits = tick(&files, behind(own)).await;
        assert!(
            matches!(&waits, Status::Applying { why, .. } if why.contains(own)),
            "{change}: {waits:?}"
        );
        let goes_on = tick(&files, behind(other)).await;
        assert!(
            matches!(&goes_on, Status::Opened { .. }),
            "{change}: {goes_on:?}"
        );
    }
}

/// Argo CD makes the application from the commit that brings the first of
/// them, so for a while there is none: the step waits, and it is no error.
#[tokio::test]
async fn a_step_waits_for_an_application_that_is_not_there_yet() {
    let files = under_way("cert-manager", INSTALLS);
    let missing = |app| Behind {
        missing: true,
        ..behind(app)
    };
    let waits = tick(&files, missing("tenir-serving")).await;
    assert!(
        matches!(&waits, Status::Applying { why, .. } if why.contains("application argocd/tenir-serving")),
        "{waits:?}"
    );
    // The platform's own is made by hand, so without it nothing is applied.
    let files = under_way("tenir-workers", POOL);
    let status = tick(&files, missing("tenir-system")).await;
    assert!(matches!(&status, Status::Failed { .. }), "{status:?}");
}

/// A patch that could mend a failed step is asked for with the component's
/// own files.
#[tokio::test]
async fn a_failed_step_s_patch_is_asked_for_with_its_files() {
    for (component, change, file) in [
        (
            "cert-manager",
            INSTALLS,
            "platform/lab/serving/cert-manager/cert-manager.yaml",
        ),
        (
            "tenir-workers",
            POOL,
            "platform/lab/system/tenir-workers/workerpool.yaml",
        ),
    ] {
        let files = under_way(component, change);
        let (status, asked) = ticked(&files, behind("none"), Checks { pass: false }).await;
        assert!(matches!(&status, Status::Opened { .. }), "{status:?}");
        assert!(asked.iter().any(|f| f == file), "{asked:?}");
    }
}
