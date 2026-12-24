// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What only models need has an application of its own, so a step of it waits
//! for that one, and a step of anything else does not.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_engine::{Engine, Job, Limits, Output};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate};
use tenir_keeper::execute::{Checker, platform_files};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome, StepResult};
use tenir_record::platform::Component;
use tenir_record::{Name, Snapshot};

/// What Argo CD says of the application named here. It has applied every
/// other one.
struct Behind {
    app: &'static str,
    missing: bool,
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
            synced: !behind,
            healthy: !behind,
            message: behind.then(|| format!("{} is Degraded", app.name)),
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
/// A removal that began longer ago than Argo CD has for it, on which ops have
/// given `answer`, when they were asked.
fn stuck(component: &str, answer: Option<&str>) -> Files {
    let packs = Index::builtin().unwrap();
    let step = packs.get(component).unwrap().steps.remove[0].id.clone();
    let entry = format!("remove-{component}-v1");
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
        files.insert(
            format!("decisions/{entry}-{step}-check.yaml"),
            Some(
                format!(
                    "kind: Decision\nversion: v1alpha1\ncluster: lab\nowner: ops\n\
                     cause: check/{component}/v1/{step}\nquestion: It is not gone.\noptions:\n\
                     \x20 - {{ id: retry, summary: Again., cost: None. }}\n\
                     \x20 - {{ id: leave, summary: Go on., cost: None. }}\n\
                     fallback: It goes on.\nopenedAt: {began}\n\
                     answer: {{ option: {answer}, by: ops-1, at: {began} }}\n"
                )
                .into_bytes(),
            ),
        );
    }
    files
}

/// A removal takes its component's files first, so Argo CD deletes it
/// whatever ops answer: the decision says that and what is left, and no
/// answer of it keeps the component.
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
        let files = stuck(component, None);
        let (status, record) = seen(&files, behind("tenir-serving")).await;
        assert!(matches!(&status, Status::Opened { .. }), "{status:?}");
        let decision = record.decisions.values().find(|d| d.is_open()).unwrap();
        let version = Index::builtin().unwrap();
        let version = version.get(component).unwrap().pin.version().to_owned();
        assert!(
            decision
                .question
                .starts_with(&format!("{component} {version} is not gone yet: ")),
            "{}",
            decision.question
        );
        assert!(
            decision.question.contains("tenir-serving is Degraded")
                && decision.question.ends_with(&format!(
                    ". Its files have left the record, so Argo CD deletes it, whatever the answer.{without}"
                )),
            "{}",
            decision.question
        );
        let options: Vec<(&str, &str, &str)> = decision
            .options
            .iter()
            .map(|o| (o.id.as_str(), o.summary.as_str(), o.cost.as_str()))
            .collect();
        let left = format!(
            "What is left of {component} takes the cluster's resources until it is gone, and nothing else for models changes before. Only a new install brings {component} back."
        );
        assert_eq!(
            options,
            [
                (
                    "retry",
                    "Ask again if it is not gone in 0 minutes.",
                    "Until then nothing else for models changes."
                ),
                ("leave", "Go on without asking again.", left.as_str()),
            ]
        );
        assert_eq!(
            decision.fallback,
            format!("Argo CD goes on deleting {component}. Only a new install brings it back.")
        );
    }
    // One whose files stay until its removal has ended is kept as it was.
    let files = stuck("ax", None);
    let (_, record) = seen(&files, behind("tenir-system")).await;
    let decision = record.decisions.values().find(|d| d.is_open()).unwrap();
    assert_eq!(decision.fallback, "ax stays as it is.");
}

/// After `leave` the keeper waits as long as it takes, and asks nobody
/// again; after `retry` it gives Argo CD its time once more. Once all is
/// gone, the removal ends, and its last try says so.
#[tokio::test]
async fn a_removal_that_ops_let_go_on_ends_when_all_is_gone() {
    let files = stuck("cert-manager", Some("leave"));
    let (status, record) = seen(&files, behind("tenir-serving")).await;
    assert!(
        matches!(&status, Status::Applying { why, .. } if why.contains("tenir-serving")),
        "{status:?}"
    );
    assert!(record.decisions.values().all(|d| !d.is_open()));

    let (status, record) = seen(&files, behind("none")).await;
    assert!(matches!(&status, Status::Opened { .. }), "{status:?}");
    let entry = |record: &Snapshot| {
        let mut entries = record.changelog.iter();
        let found = entries.find(|((_, id), _)| id.as_str() == "remove-cert-manager-v1");
        found.unwrap().1.clone()
    };
    let ended = entry(&record);
    assert_eq!(ended.outcome, Some(Outcome::Done));
    let results: Vec<_> = ended.steps.iter().map(|s| s.result.unwrap()).collect();
    assert_eq!(results, [StepResult::Failed, StepResult::Passed]);
    let lab = Name::new("lab").unwrap();
    assert!(record.platforms[&lab].component("cert-manager").is_none());

    let files = stuck("cert-manager", Some("retry"));
    let (status, record) = seen(&files, behind("tenir-serving")).await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.ends_with("try 2")),
        "{status:?}"
    );
    assert_eq!(entry(&record).steps.last().unwrap().result, None);
}

const POOL: &str = r#"{"phase":"install","step":"pool","entry":"install-tenir-workers-v1-0-1"}"#;

fn behind(app: &'static str) -> Behind {
    Behind {
        app,
        missing: false,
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
    let missing = |app| Behind { app, missing: true };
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
