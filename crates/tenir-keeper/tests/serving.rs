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
use tenir_record::changelog::{CheckRecord, CheckResult};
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

async fn tick(files: &Files, engine: Behind) -> Status {
    ticked(files, engine, Checks { pass: true }).await.0
}

/// The tick's status, and the files that a patch was asked for with.
async fn ticked(files: &Files, engine: Behind, checks: Checks) -> (Status, Vec<String>) {
    let dir = TempDir::new().unwrap();
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(
        dir.path(),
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
    let mut keeper = keeper.with(engine, checks, inputs);
    let asked = Arc::new(Asked::default());
    keeper.engine = asked.clone();
    let status = keeper.tick().await;
    let files = asked.0.lock().unwrap().clone();
    (status, files)
}

const INSTALLS: &str =
    r#"{"phase":"install","step":"cert-manager","entry":"install-cert-manager-v1-21-4"}"#;
const REMOVES: &str =
    r#"{"phase":"remove","step":"cert-manager","entry":"remove-cert-manager-v1-21-4"}"#;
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
