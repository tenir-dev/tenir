// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The first build of an empty cluster: one pull request with every install
//! step of every component, checked step by step once Argo CD has applied
//! each, and ended, done or undone whole, in one pull request more.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, ObjectRef, ObjectsApplied};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost};
use tenir_keeper::checks::waits::{Cause, Cure, SizeChoice, StepWait, Waiting};
use tenir_keeper::execute::Checker;
use tenir_keeper::plan::Inputs;
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome, StepResult};
use tenir_record::platform::Component;
use tenir_record::{ChangelogEntry, Name, Snapshot};

/// Argo CD applied everything, and it is healthy.
struct Applies;

impl GitOpsEngine for Applies {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            revision: Some(revision.to_owned()),
            synced: true,
            healthy: true,
            message: None,
        })
    }
}

/// Argo CD ended the build's sync Failed at its access-policy Job, and left
/// every object of the later waves unapplied, as on kind; once the build is
/// undone, everything is applied.
struct FailsAtAccessPolicy;

impl GitOpsEngine for FailsAtAccessPolicy {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Applies
            .applied(
                &AppRef {
                    namespace: String::new(),
                    name: String::new(),
                },
                revision,
            )
            .await
    }

    async fn objects_applied(
        &self,
        _: &AppRef,
        _: &str,
        objects: &[ObjectRef],
    ) -> Result<ObjectsApplied, tenir_cluster::Error> {
        let later = ["tenir-system", "tenir-workers", "ax-system"];
        Ok(ObjectsApplied {
            unsynced: objects
                .iter()
                .filter(|o| {
                    later.contains(&o.namespace.as_str())
                        || (o.kind == "Namespace" && later.contains(&o.name.as_str()))
                })
                .map(|o| (o.clone(), "OutOfSync".to_owned()))
                .collect(),
            failed: objects
                .iter()
                .filter(|o| o.kind == "Job" && o.name == "agent-substrate-access-policy")
                .map(|o| {
                    (
                        o.clone(),
                        "Job has reached the specified backoff limit".to_owned(),
                    )
                })
                .collect(),
            operation_failed: Some(
                "one or more synchronization tasks completed unsuccessfully".into(),
            ),
            applied_now: objects
                .iter()
                .filter(|o| {
                    !(later.contains(&o.namespace.as_str())
                        || (o.kind == "Namespace" && later.contains(&o.name.as_str())))
                })
                .cloned()
                .collect(),
            ..ObjectsApplied::default()
        })
    }
}

/// Argo CD has applied every wave but Tenir's objects in tenir-system, as
/// if their wave were still under way.
struct AppliesTheFirstWaves;

impl GitOpsEngine for AppliesTheFirstWaves {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Applies
            .applied(
                &AppRef {
                    namespace: String::new(),
                    name: String::new(),
                },
                revision,
            )
            .await
    }

    async fn objects_applied(
        &self,
        _: &AppRef,
        _: &str,
        objects: &[ObjectRef],
    ) -> Result<ObjectsApplied, tenir_cluster::Error> {
        let tenir = |o: &&ObjectRef| o.namespace == "tenir-system";
        Ok(ObjectsApplied {
            unsynced: objects
                .iter()
                .filter(tenir)
                .map(|o| (o.clone(), "OutOfSync".to_owned()))
                .collect(),
            applied_now: objects.iter().filter(|o| !tenir(o)).cloned().collect(),
            ..ObjectsApplied::default()
        })
    }
}

/// Argo CD has applied every object, and its operation is at wave 1: it
/// has applied Argo CD's projects and applications, and nothing of a later
/// wave yet.
struct AtWaveOne;

impl GitOpsEngine for AtWaveOne {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        AppliesNothing
            .applied(
                &AppRef {
                    namespace: String::new(),
                    name: String::new(),
                },
                revision,
            )
            .await
    }

    async fn objects_applied(
        &self,
        _: &AppRef,
        _: &str,
        objects: &[ObjectRef],
    ) -> Result<ObjectsApplied, tenir_cluster::Error> {
        Ok(ObjectsApplied {
            applied_now: objects
                .iter()
                .filter(|o| o.kind == "AppProject" || o.kind == "Application")
                .cloned()
                .collect(),
            ..ObjectsApplied::default()
        })
    }
}

/// Argo CD has applied nothing of the build yet.
struct AppliesNothing;

impl GitOpsEngine for AppliesNothing {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            revision: Some(revision.to_owned()),
            synced: false,
            healthy: false,
            message: Some("waiting for the sync".into()),
        })
    }
}

/// Passes every check but the step named, as `component/step`, and counts
/// how often each step is checked.
#[derive(Default)]
struct Checks {
    failing: Option<&'static str>,
    /// A step whose Job's try failed, and that may be tried again.
    trying: Option<&'static str>,
    /// What each step's Jobs say of their tries.
    tried: Option<&'static str>,
    checked: Mutex<BTreeMap<String, usize>>,
    /// The step that waits, as `component/step`, and what for.
    held: Option<(&'static str, StepWait)>,
}

impl Checks {
    fn failing(step: &'static str) -> Self {
        Self {
            failing: Some(step),
            ..Self::default()
        }
    }
}

impl Checker for Checks {
    async fn check(
        &self,
        _: &Name,
        component: &Component,
        _: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        let id = format!("{}/{}", component.name, step.id);
        *self.checked.lock().unwrap().entry(id.clone()).or_default() += 1;
        let failing = self.failing == Some(id.as_str());
        vec![CheckRecord {
            name: format!("{}-ready", step.id),
            result: if failing {
                CheckResult::Failed
            } else if self.trying == Some(id.as_str()) {
                CheckResult::Unknown
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: if failing {
                "the pods are not ready".into()
            } else {
                "ready".into()
            },
        }]
    }

    async fn tried(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        self.tried
            .map(|words| CheckRecord {
                name: format!("{}-job", step.id),
                result: CheckResult::Failed,
                at: now(),
                evidence: words.into(),
            })
            .into_iter()
            .collect()
    }

    async fn held(
        &self,
        _: &Name,
        component: &Component,
        _: &Pack,
        step: &Step,
    ) -> Option<StepWait> {
        let id = format!("{}/{}", component.name, step.id);
        self.held
            .as_ref()
            .filter(|(at, _)| *at == id)
            .map(|(_, wait)| wait.clone())
    }
}

impl Checker for &Checks {
    async fn check(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Vec<CheckRecord> {
        (*self).check(cluster, component, pack, step).await
    }

    async fn held(
        &self,
        cluster: &Name,
        component: &Component,
        pack: &Pack,
        step: &Step,
    ) -> Option<StepWait> {
        (*self).held(cluster, component, pack, step).await
    }
}

fn read_tree(root: &Path) -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut Files) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(relative, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

/// A cluster that holds nothing yet: a charter and its accepted workloads,
/// no platform. Ops hear of decisions through a webhook.
fn empty() -> Files {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/empty");
    let mut files = read_tree(&root);
    let charter = String::from_utf8(files["charter/lab.yaml"].clone().unwrap()).unwrap()
        + "notify:\n  ops: tenir-notify-ops\n";
    files.insert("charter/lab.yaml".into(), Some(charter.into_bytes()));
    files
}

fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    }
}

/// The planner's inputs on a cluster where `tenir install` applied Argo CD
/// and the keeper: Tenir builds Argo CD's own objects and the keeper's too.
fn inputs() -> Inputs {
    Inputs {
        keeper_image: "ghcr.io/tenir-dev/tenir:0.6.2".into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: false,
        today: None,
        also: vec!["tenir".into()],
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    }
}

fn gate(passes: bool) -> Box<GateFn> {
    Box::new(move |_| if passes { Gate::Passed } else { Gate::Pending })
}

/// What ops heard, by crew.
type Heard = Arc<Mutex<Vec<(String, String)>>>;

/// A webhook that keeps what it is sent, and its address.
async fn webhook() -> (Heard, String) {
    let heard: Heard = Arc::default();
    let kept = heard.clone();
    let app = axum::Router::new().route(
        "/{crew}",
        axum::routing::post(
            move |axum::extract::Path(crew): axum::extract::Path<String>,
                  axum::Json(body): axum::Json<serde_json::Value>| {
                let kept = kept.clone();
                async move {
                    kept.lock()
                        .unwrap()
                        .push((crew, body["text"].as_str().unwrap_or_default().to_owned()));
                    "ok"
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (heard, format!("http://{address}/ops"))
}

/// The webhooks' addresses, by Secret.
struct Hooks(BTreeMap<String, String>);

impl tenir_keeper::notify::Webhooks for Hooks {
    fn url<'a>(
        &'a self,
        secret: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async move { self.0.get(secret).cloned() })
    }
}

fn keeper<G: GitOpsEngine, C: Checker>(
    host: LocalHost,
    gitops: G,
    checks: C,
    ops: &str,
) -> Keeper<LocalHost, GitDir, G, C> {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let source = GitDir(host.repository().to_owned());
    Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_notifier(Arc::new(tenir_keeper::notify::Notifier {
        webhooks: Box::new(Hooks(
            [("tenir-notify-ops".to_owned(), ops.to_owned())].into(),
        )),
        http: reqwest::Client::new(),
        record_url: "https://github.com/acme/record".into(),
    }))
    .with(gitops, checks, inputs())
}

/// Ticks until the keeper has nothing to do, or `limit` ticks.
async fn ticks<H, S, G, C>(keeper: &Keeper<H, S, G, C>, limit: usize) -> Vec<Status>
where
    H: GitHost + Sync,
    S: tenir_keeper::RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    let mut seen = Vec::new();
    for _ in 0..limit {
        let status = keeper.tick().await;
        let done = matches!(
            status,
            Status::Idle { .. } | Status::HeldBack { .. } | Status::Failed { .. }
        );
        seen.push(status);
        if done {
            break;
        }
    }
    seen
}

fn opened(seen: &[Status]) -> Vec<String> {
    seen.iter()
        .filter_map(|s| match s {
            Status::Opened { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

async fn main_record(host: &LocalHost) -> Snapshot {
    let head = host.head().await.unwrap();
    let (snapshot, errors) = Snapshot::from_git(host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    snapshot
}

fn build_entry(record: &Snapshot) -> (String, ChangelogEntry) {
    record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with("build-lab-"))
        .map(|((_, id), e)| (id.to_string(), e.clone()))
        .expect("the build's entry")
}

const STEPS: [&str; 9] = [
    "argo-cd-argo-cd",
    "argo-cd-applications",
    "agent-substrate-installer-access",
    "agent-substrate-install",
    "agent-substrate-access-policy",
    "tenir-keeper",
    "tenir-workers-pool",
    "ax-database",
    "ax-server",
];

#[tokio::test]
async fn a_first_build_is_one_pull_request_checked_step_by_step() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (heard, ops) = webhook().await;
    let checks = Checks::default();
    let keeper = keeper(host, Applies, &checks, &ops);
    let seen = ticks(&keeper, 40).await;
    assert!(
        matches!(seen.last(), Some(Status::Idle { .. })),
        "{seen:#?}"
    );
    assert_eq!(
        opened(&seen),
        [
            "Build the platform on lab: 9 steps of 5 components",
            "Build the platform on lab: done",
        ],
        "{seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    let lab = Name::new("lab").unwrap();
    let platform = &record.platforms[&lab];
    assert!(platform.build.is_none());
    let names: Vec<&str> = platform
        .components
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["argo-cd", "agent-substrate", "tenir", "tenir-workers", "ax"]
    );
    assert!(platform.components.iter().all(|c| c.change.is_none()));
    let (_, entry) = build_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let ids: Vec<&str> = entry.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, STEPS);
    for step in &entry.steps {
        assert_eq!(step.result, Some(StepResult::Passed), "{}", step.id);
        assert_eq!(step.checks[0].name, "applied", "{}", step.id);
        assert!(
            step.checks[0]
                .evidence
                .starts_with("Argo CD applied the step's "),
            "{}: {}",
            step.id,
            step.checks[0].evidence
        );
    }
    // Each step was checked once, in the build's order.
    assert!(checks.checked.lock().unwrap().values().all(|n| *n == 1));
    // The build ended with the gate's render holding, and Argo CD's retries
    // back on tenir-system.
    let mismatches = tenir_packs::render::check(
        &record,
        &Index::builtin().unwrap(),
        &tenir_packs::render::ArgoCd,
    );
    assert!(mismatches.is_empty(), "{mismatches:#?}");
    let applications =
        String::from_utf8_lossy(&record.files["platform/lab/system/argo-cd/applications.yaml"])
            .into_owned();
    assert!(!applications.contains("retry"), "{applications}");
    assert!(
        heard.lock().unwrap().is_empty(),
        "a build that passes asks nobody"
    );
}

/// The build's pull request: what the gate judges, and what ops read.
#[tokio::test]
async fn the_build_s_pull_request_is_judged_step_by_step_and_says_what_it_does() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(false)).unwrap();
    let (_, ops) = webhook().await;
    let keeper = keeper(host, Applies, Checks::default(), &ops);
    let status = keeper.tick().await;
    let Status::Opened { change, title } = status else {
        panic!("{status:#?}");
    };
    assert_eq!(title, "Build the platform on lab: 9 steps of 5 components");
    let host = &keeper.host;
    let found = host
        .all_open_changes()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.change.number == change)
        .unwrap();
    let (base, _) = Snapshot::from_git(host.repository(), "main").unwrap();
    let (head, errors) = Snapshot::from_git(host.repository(), &found.head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    let lab = Name::new("lab").unwrap();
    let build = head.platforms[&lab]
        .build
        .clone()
        .expect("the build is under way");
    assert_eq!(build.from, host.head().await.unwrap().0);
    // During the build, tenir-system is tried once.
    assert!(
        String::from_utf8_lossy(&head.files["platform/lab/system/argo-cd/applications.yaml"])
            .contains("limit: 0")
    );
    // The gate: each of the nine steps needs ops, and one approval meets
    // them all.
    let packs = Index::builtin().unwrap();
    let mismatches =
        tenir_packs::render::check_change(&base, &head, &packs, &tenir_packs::render::ArgoCd);
    assert!(mismatches.is_empty(), "{mismatches:#?}");
    let judge = |approvals: &[String]| {
        tenir_charter::verdict(
            tenir_charter::Revision {
                snapshot: &base,
                errors: &[],
            },
            tenir_charter::Revision {
                snapshot: &head,
                errors: &[],
            },
            tenir_charter::Request {
                actor: "tenir[bot]",
                pushers: Some(&["tenir[bot]".to_owned()]),
                approvals,
                rendered: true,
                now: now(),
            },
            &packs,
        )
    };
    let waiting = judge(&[]);
    assert!(!waiting.passed);
    let steps: Vec<&str> = waiting
        .verdicts
        .iter()
        .filter(|v| v.change.contains(" at step ") && !v.allowed())
        .map(|v| v.change.as_str())
        .collect();
    assert_eq!(steps.len(), 9, "{}", waiting.to_text());
    assert!(
        judge(&["avery".to_owned()]).passed,
        "{}",
        judge(&["avery".to_owned()]).to_text()
    );
    let pull: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("pulls").join(format!("{change}.json"))).unwrap(),
    )
    .unwrap();
    insta::assert_snapshot!(pull["body"].as_str().unwrap());
}

/// A failed step undoes the build whole, in one pull request with one
/// decision, and ops hear of it once.
async fn fails_at(step: &'static str) -> (Snapshot, Vec<Status>, Vec<(String, String)>) {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (heard, ops) = webhook().await;
    let keeper = keeper(host, Applies, Checks::failing(step), &ops);
    let seen = ticks(&keeper, 40).await;
    assert!(
        matches!(seen.last(), Some(Status::HeldBack { .. })),
        "{seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    // The webhook's messages arrive on their own task.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let heard = heard.lock().unwrap().clone();
    (record, seen, heard)
}

fn undone_as_designed(record: &Snapshot, failed: &str) {
    let lab = Name::new("lab").unwrap();
    let platform = &record.platforms[&lab];
    assert!(platform.build.is_none());
    let names: Vec<&str> = platform
        .components
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ["argo-cd", "tenir"], "Argo CD and Tenir stay");
    let (id, entry) = build_entry(record);
    assert_eq!(entry.outcome, Some(Outcome::Undone));
    let at = STEPS.iter().position(|s| *s == failed).unwrap();
    for (k, step) in entry.steps.iter().enumerate() {
        let want = match k.cmp(&at) {
            std::cmp::Ordering::Less => StepResult::Passed,
            std::cmp::Ordering::Equal => StepResult::Failed,
            std::cmp::Ordering::Greater => StepResult::Undone,
        };
        assert_eq!(step.result, Some(want), "{}", step.id);
        assert!(step.finished_at.is_some(), "{}", step.id);
    }
    let decisions: Vec<_> = record.decisions.values().filter(|d| d.is_open()).collect();
    assert_eq!(decisions.len(), 1, "one decision");
    assert_eq!(decisions[0].owner, tenir_record::Crew::Ops);
    assert!(
        record
            .decisions
            .keys()
            .any(|k| k.as_str() == format!("{id}-{failed}-check")),
        "{:?}",
        record.decisions.keys().collect::<Vec<_>>()
    );
    // The keeper is back as `tenir install` applied it, without Agent
    // Substrate's certificates.
    let keeper = String::from_utf8_lossy(&record.files["platform/lab/system/tenir/keeper.yaml"])
        .into_owned();
    assert!(!keeper.contains("podidentity.podcert.ate.dev"), "{keeper}");
    let mismatches = tenir_packs::render::check(
        record,
        &Index::builtin().unwrap(),
        &tenir_packs::render::ArgoCd,
    );
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[tokio::test]
async fn a_failure_at_the_first_step_undoes_the_build_and_ops_may_build_nothing() {
    let (record, seen, heard) = fails_at("argo-cd/argo-cd").await;
    undone_as_designed(&record, "argo-cd-argo-cd");
    assert_eq!(
        opened(&seen),
        [
            "Build the platform on lab: 9 steps of 5 components",
            "Build the platform on lab: the argo-cd-argo-cd step failed its checks",
        ]
    );
    let decision = record.decisions.values().find(|d| d.is_open()).unwrap();
    let leave = decision
        .options
        .iter()
        .find(|o| o.id.as_str() == "leave")
        .unwrap();
    assert_eq!(leave.summary, "Build nothing for now.");
    assert_eq!(heard.len(), 1, "{heard:#?}");
}

#[tokio::test]
async fn a_failure_at_a_middle_step_undoes_the_build_whole() {
    let (record, seen, heard) = fails_at("agent-substrate/access-policy").await;
    undone_as_designed(&record, "agent-substrate-access-policy");
    assert_eq!(opened(&seen).len(), 2, "{seen:#?}");
    let decision = record.decisions.values().find(|d| d.is_open()).unwrap();
    assert!(
        decision
            .cause
            .starts_with("check/agent-substrate/v1.0.1/access-policy"),
        "{}",
        decision.cause
    );
    let leave = decision
        .options
        .iter()
        .find(|o| o.id.as_str() == "leave")
        .unwrap();
    assert_eq!(leave.summary, "Leave agent-substrate out for now.");
    assert_eq!(heard.len(), 1, "{heard:#?}");
    assert!(heard[0].1.contains("access-policy"), "{heard:#?}");
}

#[tokio::test]
async fn a_failure_at_the_last_step_keeps_every_step_s_evidence() {
    let (record, _, heard) = fails_at("ax/server").await;
    undone_as_designed(&record, "ax-server");
    let (_, entry) = build_entry(&record);
    assert!(
        entry.steps[..8].iter().all(|s| !s.checks.is_empty()),
        "the steps that passed keep their evidence"
    );
    assert_eq!(heard.len(), 1);
}

/// Argo CD ended the sync Failed: the step it failed at fails at once, long
/// before its thirty minutes, with Argo CD's own words.
#[tokio::test]
async fn a_sync_that_argo_cd_ends_failed_fails_its_step_at_once() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (heard, ops) = webhook().await;
    let keeper = keeper(host, FailsAtAccessPolicy, Checks::default(), &ops);
    assert_eq!(keeper.apply_within, tenir_keeper::APPLY_WITHIN);
    let seen = ticks(&keeper, 40).await;
    assert!(
        matches!(seen.last(), Some(Status::HeldBack { .. })),
        "{seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    undone_as_designed(&record, "agent-substrate-access-policy");
    let (_, entry) = build_entry(&record);
    let failed = &entry.steps[4];
    assert_eq!(failed.checks.len(), 1);
    assert_eq!(failed.checks[0].name, "applied");
    assert!(
        failed.checks[0]
            .evidence
            .contains("Argo CD ended the sync Failed at")
            && failed.checks[0]
                .evidence
                .contains("Job has reached the specified backoff limit"),
        "{}",
        failed.checks[0].evidence
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(heard.lock().unwrap().len(), 1);
}

/// What ops read of a step that failed for good, in the entry and in the
/// decision, says how often its Job was tried and what the last try said.
#[tokio::test]
async fn a_step_that_argo_cd_ends_failed_says_how_often_its_job_was_tried() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (_, ops) = webhook().await;
    let checks = Checks {
        tried: Some("the Job failed after 3 tries: `Error: rollout timed out`"),
        ..Checks::default()
    };
    let keeper = keeper(host, FailsAtAccessPolicy, checks, &ops);
    let seen = ticks(&keeper, 40).await;
    assert!(
        matches!(seen.last(), Some(Status::HeldBack { .. })),
        "{seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    undone_as_designed(&record, "agent-substrate-access-policy");
    let (_, entry) = build_entry(&record);
    assert_eq!(entry.steps[4].checks[1].name, "access-policy-job");
    let decision = record.decisions.values().find(|d| d.is_open()).unwrap();
    let mut said = vec![decision.question.clone()];
    for file in std::fs::read_dir(dir.path().join("pulls")).unwrap() {
        let pull = std::fs::read_to_string(file.unwrap().path()).unwrap();
        let pull: serde_json::Value = serde_json::from_str(&pull).unwrap();
        if pull["title"]
            .as_str()
            .unwrap()
            .contains("failed its checks")
        {
            said.push(pull["body"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(said.len(), 2, "the decision and the undo's pull request");
    for text in said {
        assert!(text.contains("failed after 3 tries"), "{text}");
    }
}

/// A step whose Job may be tried again is not failed: the build waits.
#[tokio::test]
async fn a_step_whose_job_may_be_tried_again_undoes_nothing() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (heard, ops) = webhook().await;
    let checks = Checks {
        trying: Some("agent-substrate/install"),
        tried: Some("1 of its 3 tries failed"),
        ..Checks::default()
    };
    let keeper = keeper(host, Applies, checks, &ops);
    let seen = ticks(&keeper, 6).await;
    assert!(
        matches!(seen.last(), Some(Status::Checking { step, .. }) if step == "install"),
        "{seen:#?}"
    );
    assert_eq!(opened(&seen).len(), 1, "{seen:#?}");
    assert!(heard.lock().unwrap().is_empty());
}

/// Until Argo CD applies a step's objects, the step waits; past its time,
/// it fails.
#[tokio::test]
async fn a_step_waits_for_its_objects_and_fails_when_its_time_is_up() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (_, ops) = webhook().await;
    let keeper = keeper(host, AppliesNothing, Checks::default(), &ops);
    let seen = ticks(&keeper, 3).await;
    assert!(
        matches!(seen.last(), Some(Status::Applying { why, .. }) if why.starts_with("argo-cd-argo-cd: ")),
        "{seen:#?}"
    );
    let mut keeper = keeper;
    keeper.apply_within = std::time::Duration::ZERO;
    let seen = ticks(&keeper, 10).await;
    assert!(
        matches!(seen.last(), Some(Status::HeldBack { .. })),
        "{seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    let (_, entry) = build_entry(&record);
    assert_eq!(entry.steps[0].result, Some(StepResult::Failed));
    assert!(
        entry.steps[0].checks[0]
            .evidence
            .starts_with("Argo CD did not apply the step's "),
        "{}",
        entry.steps[0].checks[0].evidence
    );
}

/// Argo CD got the application again only now: Tenir was taken off in the
/// middle of the build, and installed again long after its merge.
struct FollowedSince(jiff::Timestamp);

impl GitOpsEngine for FollowedSince {
    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        AppliesNothing.applied(app, revision).await
    }

    async fn since(&self, _: &AppRef) -> Result<Option<jiff::Timestamp>, tenir_cluster::Error> {
        Ok(Some(self.0))
    }
}

/// A build that Tenir was taken off in the middle of is not undone the
/// moment Tenir is back: its step has all of its time again.
#[tokio::test]
async fn a_build_goes_on_when_tenir_is_installed_again_long_after() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (_, ops) = webhook().await;
    let followed = FollowedSince(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1));
    let mut keeper = keeper(host, followed, Checks::default(), &ops);
    // Every other time a step has is up.
    keeper.apply_within = std::time::Duration::ZERO;
    let seen = ticks(&keeper, 6).await;
    assert!(
        matches!(seen.last(), Some(Status::Applying { why, .. }) if why.starts_with("argo-cd-argo-cd: ")),
        "{seen:#?}"
    );
}

/// A step's objects are synced as soon as Argo CD has created them, a Job
/// while it runs. So a step is checked once Argo CD is past its wave, as
/// Argo CD moves on only once a wave's objects are healthy: here wave 0's
/// step is checked, and wave 1's waits.
#[tokio::test]
async fn a_step_is_checked_once_argo_cd_is_past_its_wave() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (_, ops) = webhook().await;
    let checks = Checks::default();
    let keeper = keeper(host, AtWaveOne, &checks, &ops);
    let seen = ticks(&keeper, 4).await;
    assert!(
        matches!(
            seen.last(),
            Some(Status::Applying { why, .. })
                if why == "argo-cd-applications: Argo CD applied it, and it is not ready yet"
        ),
        "{seen:#?}"
    );
    let checked = checks.checked.lock().unwrap().clone();
    assert_eq!(
        checked.keys().collect::<Vec<_>>(),
        ["argo-cd/argo-cd"],
        "{checked:?}"
    );
    assert_eq!(keeper.build_waits(), None, "nothing says what it waits for");
}

/// The database's volume, refused, as a cluster says it.
fn volume_refused() -> StepWait {
    let name = "data-postgres-0";
    StepWait::of(
        Waiting {
            namespace: "ate-system".into(),
            cause: Cause::Volume {
                name: name.into(),
                size: "500Gi".into(),
                stateful_set: Some("postgres".into()),
                quota: true,
            },
            cure: Cure::Someone,
            short: format!("volume claim ate-system/{name} was refused"),
            what: format!("volume claim ate-system/{name} asks for 500Gi, and was refused"),
            said: Some(("The cluster", "Quota 'SSD_TOTAL_GB' exceeded".into())),
        },
        Some(&SizeChoice {
            charter: "charter/lab.yaml".into(),
            size: "500Gi".into(),
        }),
    )
}

const REFUSED: &str = "volume claim ate-system/data-postgres-0 asks for 500Gi, and was refused. The cluster says: `Quota 'SSD_TOTAL_GB' exceeded`";

/// Two steps are in wave 1, and it is the second that waits: the status
/// names that one, what it waits for and what to do, long before its time
/// is up; and once it is up, the undo's pull request, the decision and the
/// entry say the same.
#[tokio::test]
async fn a_build_whose_volume_is_refused_says_so_while_it_waits_and_once_it_is_undone() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (heard, ops) = webhook().await;
    let checks = Checks {
        held: Some(("agent-substrate/install", volume_refused())),
        ..Checks::default()
    };
    let mut keeper = keeper(host, AtWaveOne, checks, &ops);
    let seen = ticks(&keeper, 4).await;
    let Some(Status::Applying { why, .. }) = seen.last() else {
        panic!("{seen:#?}");
    };
    assert!(
        why.starts_with(&format!(
            "agent-substrate-install: {REFUSED}. Have the quota raised: the cluster tries again by itself, and the build goes on. Waiting alone does not cure it: at "
        )) && why.ends_with(" UTC Tenir undoes the build and asks ops what to do"),
        "{why}"
    );
    let waits = keeper.build_waits().expect("the build waits");
    assert_eq!(
        (waits.step.as_str(), waits.cure),
        ("agent-substrate-install", Cure::Someone)
    );

    keeper.apply_within = std::time::Duration::ZERO;
    let seen = ticks(&keeper, 10).await;
    assert!(
        matches!(seen.last(), Some(Status::HeldBack { .. })),
        "{seen:#?}"
    );
    assert_eq!(keeper.build_waits(), None, "no build is under way");
    let title = "Build the platform on lab: volume claim ate-system/data-postgres-0 was refused, so the agent-substrate-install step failed its checks";
    assert_eq!(opened(&seen), [title]);
    let record = main_record(&keeper.host).await;
    let (_, entry) = build_entry(&record);
    let failed = entry
        .steps
        .iter()
        .find(|s| s.result == Some(StepResult::Failed))
        .unwrap();
    assert_eq!(failed.id.as_str(), "agent-substrate-install");
    assert_eq!(failed.checks.last().unwrap().evidence, REFUSED);
    let decision = record.decisions.values().find(|d| d.is_open()).unwrap();
    let undo = std::fs::read_dir(dir.path().join("pulls"))
        .unwrap()
        .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
        .map(|text| serde_json::from_str::<serde_json::Value>(&text).unwrap())
        .find(|pull| pull["title"] == title)
        .expect("the undo's pull request");
    let (body, checked) = undo["body"]
        .as_str()
        .unwrap()
        .split_once("\n\n## What the checks said\n\n")
        .expect("what Argo CD said comes last");
    assert!(
        checked.starts_with("- applied: Argo CD applied the step at ")
            && checked.lines().count() == 1,
        "{checked}"
    );
    insta::assert_snapshot!(
        format!("{body}\n\n--- the decision ---\n\n{}", decision.question),
        @r"
    The install step of agent-substrate v1.0.1 could not finish: volume claim ate-system/data-postgres-0 asks for 500Gi, and was refused. The cluster says: `Quota 'SSD_TOTAL_GB' exceeded`.

    ## What to do

    Have the quota raised, then build again. Or ask for less: set `databaseVolume.size` in `charter/lab.yaml` to less than 500Gi, through a pull request, and delete what this try left, which holds no data, since the volume was never made: `kubectl -n ate-system delete statefulset postgres`, then `kubectl -n ate-system delete pvc data-postgres-0`. Then build again.

    ## The undo

    This pull request undoes the build whole: agent-substrate, tenir-workers and ax come out of the platform, and Argo CD, which keeps the cluster as the record says, deletes their objects, the last steps' first. Argo CD and Tenir stay as `tenir install` applied them. What Agent Substrate's installer made itself, such as its namespace and its database, stays, and the next build goes on with it.

    The decision asks ops whether to try again, which opens the build again once this has merged, or to leave agent-substrate and what needs it out of the next build.

    --- the decision ---

    The install step of agent-substrate v1.0.1 could not finish in the platform's first build, which is undone whole: volume claim ate-system/data-postgres-0 asks for 500Gi, and was refused. The cluster says: `Quota 'SSD_TOTAL_GB' exceeded`. Have the quota raised, then build again. Or ask for less: set `databaseVolume.size` in `charter/lab.yaml` to less than 500Gi, through a pull request, and delete what this try left, which holds no data, since the volume was never made: `kubectl -n ate-system delete statefulset postgres`, then `kubectl -n ate-system delete pvc data-postgres-0`. Then build again.
    "
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(heard.lock().unwrap()[0].1.contains(REFUSED));
}

/// A reason that may pass is said calmly while the build waits, and it ends
/// no build: only the step's time does.
#[tokio::test]
async fn a_build_that_may_still_go_on_says_so_calmly() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (heard, ops) = webhook().await;
    let starts = StepWait::of(
        Waiting {
            namespace: "ate-system".into(),
            cause: Cause::Room,
            cure: Cure::MayPass,
            short: "pod ate-system/postgres-0 fits on no node".into(),
            what: "pod ate-system/postgres-0 fits on no node yet, and the cluster is adding one"
                .into(),
            said: None,
        },
        None,
    );
    let checks = Checks {
        held: Some(("agent-substrate/install", starts)),
        ..Checks::default()
    };
    let keeper = keeper(host, AtWaveOne, checks, &ops);
    let seen = ticks(&keeper, 6).await;
    assert!(
        matches!(seen.last(), Some(Status::Applying { why, .. })
            if why == "agent-substrate-install: pod ate-system/postgres-0 fits on no node yet, and the cluster is adding one. It may still pass by itself"),
        "{seen:#?}"
    );
    assert_eq!(opened(&seen).len(), 1, "{seen:#?}");
    assert!(heard.lock().unwrap().is_empty());
}

/// A keeper that restarts midway checks again what it held: the steps that
/// passed are checked anew, and the build ends once, as one pull request.
#[tokio::test]
async fn a_keeper_that_restarts_midway_checks_again_what_it_held() {
    let dir = TempDir::new().unwrap();
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), gate(true)).unwrap();
    let (heard, ops) = webhook().await;
    let first = Checks::default();
    let before = keeper(host, AppliesTheFirstWaves, &first, &ops);
    let seen = ticks(&before, 4).await;
    assert!(
        matches!(seen.last(), Some(Status::Applying { why, .. }) if why.starts_with("tenir-keeper: ")),
        "{seen:#?}"
    );
    assert_eq!(
        first.checked.lock().unwrap().len(),
        5,
        "the first five steps passed"
    );
    drop(before);
    let again = LocalHost::open(dir.path(), "tenir[bot]", identity(), gate(true)).unwrap();
    let second = Checks::default();
    let after = keeper(again, Applies, &second, &ops);
    let seen = ticks(&after, 20).await;
    assert!(
        matches!(seen.last(), Some(Status::Idle { .. })),
        "{seen:#?}"
    );
    assert_eq!(
        opened(&seen),
        ["Build the platform on lab: done"],
        "{seen:#?}"
    );
    let checked = second.checked.lock().unwrap().clone();
    assert_eq!(checked.len(), 9, "{checked:?}");
    assert!(checked.values().all(|n| *n == 1), "{checked:?}");
    let record = main_record(&after.host).await;
    let (_, entry) = build_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Done));
    assert!(heard.lock().unwrap().is_empty());
}

/// A keeper that restarts while the undo waits for its gate finds it, and
/// tells no one again.
#[tokio::test]
async fn a_keeper_that_restarts_with_the_undo_open_tells_no_one_twice() {
    let dir = TempDir::new().unwrap();
    let not_the_undo = || -> Box<GateFn> {
        Box::new(|input| {
            if input.paths.iter().any(|p| p.starts_with("decisions/")) {
                Gate::Pending
            } else {
                Gate::Passed
            }
        })
    };
    let host = LocalHost::create(
        dir.path(),
        &empty(),
        "tenir[bot]",
        identity(),
        not_the_undo(),
    )
    .unwrap();
    let (heard, ops) = webhook().await;
    let before = keeper(host, Applies, Checks::failing("ax/server"), &ops);
    let seen = ticks(&before, 6).await;
    assert!(
        matches!(seen.last(), Some(Status::Waiting { .. })),
        "{seen:#?}"
    );
    assert_eq!(
        opened(&seen),
        [
            "Build the platform on lab: 9 steps of 5 components",
            "Build the platform on lab: the ax-server step failed its checks",
        ]
    );
    drop(before);
    let again = LocalHost::open(dir.path(), "tenir[bot]", identity(), not_the_undo()).unwrap();
    let after = keeper(again, Applies, Checks::failing("ax/server"), &ops);
    let seen = ticks(&after, 3).await;
    assert!(
        seen.iter().all(|s| matches!(s, Status::Waiting { .. })),
        "{seen:#?}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        heard.lock().unwrap().len(),
        1,
        "{:#?}",
        heard.lock().unwrap()
    );
}

/// A build that ops close without a merge is recorded as declined, and the
/// platform is not offered again, whole or step by step.
#[tokio::test]
async fn a_declined_build_is_not_opened_again_whole_or_step_by_step() {
    let dir = TempDir::new().unwrap();
    let changelog_only: Box<GateFn> = Box::new(|input| {
        if input.paths.iter().all(|p| p.starts_with("changelog/")) {
            Gate::Passed
        } else {
            Gate::Pending
        }
    });
    let host = LocalHost::create(
        dir.path(),
        &empty(),
        "tenir[bot]",
        identity(),
        changelog_only,
    )
    .unwrap();
    let (_, ops) = webhook().await;
    let keeper = keeper(host, Applies, Checks::default(), &ops);
    let Status::Opened { change, .. } = keeper.tick().await else {
        panic!("the build opens");
    };
    let found = keeper
        .host
        .all_open_changes()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.change.number == change)
        .unwrap();
    keeper.host.close(&found.change).unwrap();
    let mut seen = Vec::new();
    for _ in 0..5 {
        seen.push(keeper.tick().await);
    }
    // The decline is recorded, merged, and nothing more opens.
    assert!(
        seen.iter().all(|s| matches!(
            s,
            Status::Declined { .. } | Status::Opened { .. } | Status::Merged { .. }
        )),
        "{seen:#?}"
    );
    assert!(
        matches!(seen.last(), Some(Status::Declined { .. })),
        "{seen:#?}"
    );
    assert!(opened(&seen).is_empty(), "nothing opens again: {seen:#?}");
    assert_eq!(
        seen.iter()
            .filter(|s| matches!(s, Status::Merged { .. }))
            .count(),
        1,
        "the decline's own record merges: {seen:#?}"
    );
    let record = main_record(&keeper.host).await;
    let (_, entry) = build_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Declined));
    assert!(
        entry
            .steps
            .iter()
            .all(|s| s.result == Some(StepResult::Declined))
    );
}

/// A first build fails its last step, and a person closes the pull request
/// that undoes it. That stops the keeper, and the status says which pull
/// request and how to go on. In the same history it goes on once it is
/// reopened. Once main is moved back to before the build, the close counts
/// no more: the build is done again from the start, its steps checked
/// again, and undone again.
#[tokio::test]
async fn a_closed_undo_stops_the_build_in_its_own_history_alone() {
    let dir = TempDir::new().unwrap();
    // The undo, which brings a decision, waits for a person.
    let undo_waits: Box<GateFn> = Box::new(|input| {
        if input.paths.iter().any(|p| p.starts_with("decisions/")) {
            Gate::Pending
        } else {
            Gate::Passed
        }
    });
    let host =
        LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), undo_waits).unwrap();
    let start = host.head().await.unwrap();
    let (_, ops) = webhook().await;
    let checks = Checks::failing("ax/server");
    let keeper = keeper(host, Applies, &checks, &ops);
    let undo = async || {
        for _ in 0..20 {
            if let Status::Waiting { change, title, .. } = keeper.tick().await {
                assert!(title.ends_with("step failed its checks"), "{title}");
                let open = keeper.host.all_open_changes().await.unwrap();
                return open
                    .into_iter()
                    .find(|c| c.change.number == change)
                    .unwrap()
                    .change;
            }
        }
        panic!("the undo never waits");
    };
    let first = undo().await;
    let checked = || checks.checked.lock().unwrap()["tenir/keeper"];
    let once = checked();
    let stopped = async || {
        let status = keeper.tick().await;
        assert!(
            matches!(&status, Status::Declined { change, way_back, .. } if *change == Some(first.number) && way_back.contains("reopen it")),
            "{status:?}"
        );
    };
    keeper.host.close(&first).unwrap();
    stopped().await;
    keeper.host.reopen(&first).unwrap();
    let waiting = keeper.tick().await;
    assert!(
        matches!(waiting, Status::Waiting { change, .. } if change == first.number),
        "{waiting:?}"
    );
    keeper.host.close(&first).unwrap();
    stopped().await;
    stopped().await;

    keeper.host.move_main(&start).unwrap();
    let again = undo().await;
    assert_ne!(again.number, first.number);
    assert_eq!(again.branch, first.branch);
    assert_eq!(checked(), once * 2, "the steps are checked again");
}

/// The same for a build that ends well: its closed end goes on once it is
/// reopened.
#[tokio::test]
async fn a_closed_end_of_a_build_goes_on_once_it_is_reopened() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = TempDir::new().unwrap();
    let passes = Arc::new(AtomicBool::new(true));
    let toggled: Box<GateFn> = {
        let passes = passes.clone();
        Box::new(move |_| {
            if passes.load(Ordering::SeqCst) {
                Gate::Passed
            } else {
                Gate::Pending
            }
        })
    };
    let host = LocalHost::create(dir.path(), &empty(), "tenir[bot]", identity(), toggled).unwrap();
    let (_, ops) = webhook().await;
    let keeper = keeper(host, Applies, Checks::default(), &ops);
    let mut done = None;
    for _ in 0..20 {
        if let Status::Opened { change, title } = keeper.tick().await
            && title.ends_with(": done")
        {
            done = Some(change);
            break;
        }
    }
    let number = done.expect("the build ends");
    passes.store(false, Ordering::SeqCst);
    let open = keeper.host.all_open_changes().await.unwrap();
    let done = &open
        .iter()
        .find(|c| c.change.number == number)
        .unwrap()
        .change;
    keeper.host.close(done).unwrap();
    let declined = keeper.tick().await;
    assert!(
        matches!(declined, Status::Declined { change, .. } if change == Some(number)),
        "{declined:?}"
    );
    keeper.host.reopen(done).unwrap();
    passes.store(true, Ordering::SeqCst);
    let merged = keeper.tick().await;
    assert!(
        matches!(merged, Status::Merged { change, .. } if change == number),
        "{merged:?}"
    );
}
