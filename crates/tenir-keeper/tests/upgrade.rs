// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! AX's upgrade with fake adapters: the keeper pauses the schedules and
//! waits for the running run, backs the database up, wraps the workload's
//! image with the new runner, proves it, switches to it and finishes; or,
//! when the proof fails, stops there and opens one decision for ops. An
//! upgrade that a revert undoes throughout goes back whole instead.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, Target};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost, NewChange};
use tenir_keeper::accepted::Judge;
use tenir_keeper::checks::scenario::{ScenarioOutcome, ScenarioPlan, ScenarioRun, Scenarios};
use tenir_keeper::execute::Checker;
use tenir_keeper::run::RunResult;
use tenir_keeper::runs::{RunSummary, RunsError};
use tenir_keeper::self_update::{Release, Releases};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::render::{ArgoCd, render};
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome, StepResult};
use tenir_record::platform::Component;
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

const OLD_AX: &str = "0123456789ab";
/// The commit this release's AX pack pins, as the built tree has it.
const NEW_AX: &str = "28c414720e32";

/// Argo CD, which applies the commit it is pinned to, and main when it is
/// pinned to none.
#[derive(Clone, Default)]
struct Applies(Arc<Mutex<Option<String>>>);

impl Applies {
    fn at(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
}

impl GitOpsEngine for Applies {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        let applies = self.at().unwrap_or_else(|| revision.to_owned());
        Ok(Applied {
            synced: applies == revision,
            revision: Some(applies),
            healthy: true,
            message: None,
        })
    }

    async fn target(&self, _: &AppRef) -> Result<Target, tenir_cluster::Error> {
        let at = self.at();
        Ok(Target {
            revision: at.clone().unwrap_or_else(|| "main".into()),
            keeps_a_pin: at.is_some(),
            synced: at,
        })
    }

    async fn pin(&self, _: &AppRef, revision: &str) -> Result<(), tenir_cluster::Error> {
        *self.0.lock().unwrap() = Some(revision.to_owned());
        Ok(())
    }
}

/// The releases of Tenir that are out.
struct Out(Vec<Release>);

impl Releases for Out {
    fn list(&self) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, String>> + Send + '_>> {
        let listed = self.0.clone();
        Box::pin(async move { Ok(listed) })
    }
}

/// Every step's check passes, but for that of the step it names, if any.
#[derive(Default)]
struct Passes(Option<&'static str>);

impl Checker for Passes {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        let fails = self.0 == Some(step.id.as_str());
        vec![CheckRecord {
            name: format!("{}-moved", step.id),
            result: if fails {
                CheckResult::Failed
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: if fails { "not ready" } else { "ready" }.into(),
        }]
    }
}

/// One run still running the first time it is asked, and none after.
#[derive(Default)]
struct OneRunning(Mutex<u32>);

impl tenir_keeper::runs::Runs for OneRunning {
    fn start<'a>(
        &'a self,
        _: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<String, RunsError>> + Send + 'a>> {
        Box::pin(async { Ok("unused".into()) })
    }
    fn list<'a>(
        &'a self,
        _: &'a WorkloadRef,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RunSummary>, RunsError>> + Send + 'a>> {
        Box::pin(async move {
            let mut asked = self.0.lock().unwrap();
            *asked += 1;
            Ok(if *asked == 1 {
                vec![RunSummary {
                    job: "notes-20261120t0600".into(),
                    started: None,
                    state: "running".into(),
                    result: None,
                }]
            } else {
                Vec::new()
            })
        })
    }
}

/// Every run passes when the plan's image holds the text, and fails
/// otherwise.
struct ByImage(String);

impl Scenarios for ByImage {
    fn run<'a>(
        &'a self,
        plan: &'a ScenarioPlan,
    ) -> Pin<Box<dyn Future<Output = ScenarioOutcome> + Send + 'a>> {
        Box::pin(async move {
            let passes = plan.template.image.contains(self.0.as_str());
            // The keeper's clock: a run ends no earlier than the entry it proves.
            let at = now();
            let runs = (0..plan.runs)
                .map(|n| ScenarioRun {
                    result: serde_json::from_value::<RunResult>(serde_json::json!({
                        "workload": "growth/notes", "run": format!("20261120t07000{n}-7f3a"),
                        "outcome": "exited", "exitCode": 0, "exitCodeFrom": "the log",
                        "readyAfterSeconds": 1.0, "ranForSeconds": 2.0, "cpuSeconds": 0.1,
                        "peakMemoryBytes": 1, "usageComplete": true, "refusedHosts": [],
                        "scenario": plan.scenario.as_str(), "logTail": "",
                    }))
                    .unwrap(),
                    passed: passes,
                    evidence: format!(
                        "{} for {}",
                        if passes { "passed" } else { "failed" },
                        plan.scenario
                    ),
                    at,
                })
                .collect();
            ScenarioOutcome {
                scenario: plan.scenario.clone(),
                runs,
                required: plan.required,
                started: at,
                finished: at,
                failed: None,
            }
        })
    }
}

/// Wraps every image as the `e…` digest.
struct Wraps;

impl tenir_keeper::trial::Trials for Wraps {
    fn wrap<'a>(
        &'a self,
        _key: &'a str,
        image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::trial::Wrap> + Send + 'a>> {
        Box::pin(async move {
            tenir_keeper::trial::Wrap::Wrapped(Box::new(tenir_oci::Wrapped {
                original: image.into(),
                layer: format!("sha256:{}", "1".repeat(64)),
                wrapped: format!("ghcr.io/acme/agents/python:wrap-2-2@sha256:{}", "e".repeat(64)),
                digest: format!("sha256:{}", "e".repeat(64)),
                copied: 0,
                inspection: serde_json::from_value(serde_json::json!({
                    "reference": image, "pinned": image, "digest": format!("sha256:{}", "f".repeat(64)),
                    "os": "linux", "architecture": "arm64", "command": ["python3"], "layers": 1, "size": 1,
                }))
                .unwrap(),
            }))
        })
    }
    fn clean_wrap<'a>(&'a self, _key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
    fn advance<'a>(
        &'a self,
        _declaration: &'a tenir_keeper::declare::Declaration,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::trial::Progress> + Send + 'a>> {
        Box::pin(async { tenir_keeper::trial::Progress::Running })
    }
    fn clean<'a>(
        &'a self,
        _declaration: &'a tenir_keeper::declare::Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

/// The built tree with `growth/notes` placed on a schedule, with one
/// scenario, and AX at an older commit. This release renders only the
/// commit it pins, so the tree stands in for the older release's.
fn base() -> Files {
    aged("ax", NEW_AX, OLD_AX)
}

/// As `base`, with `component` at `old` instead of `at`.
fn aged(component: &str, at: &str, old: &str) -> Files {
    let mut files = built(&Index::builtin().unwrap(), &[]);
    at_version(&mut files, component, at, old);
    files.into_iter().map(|(k, v)| (k, Some(v))).collect()
}

/// Puts `component` at `to` instead of `from` in the platform file.
fn at_version(files: &mut BTreeMap<String, Vec<u8>>, component: &str, from: &str, to: &str) {
    let text = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    let entry = text
        .find(&format!("  - name: {component}\n"))
        .expect("the component's entry");
    let version = format!("    version: {from}\n");
    let line = entry + text[entry..].find(&version).expect("its version");
    let platform = format!(
        "{}    version: {to}\n{}",
        &text[..line],
        &text[line + version.len()..]
    );
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
}

/// The built tree with `growth/notes` placed, as the release with `packs`
/// renders it, with each component of `at` at its version.
fn built(packs: &Index, at: &[(&str, &str, &str)]) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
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
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files.retain(|path, _| !path.starts_with("workloads/"));
    let original = format!("docker.io/library/python@sha256:{}", "c".repeat(64));
    let wrapped = format!(
        "ghcr.io/acme/agents/python:wrap-1-2@sha256:{}",
        "d".repeat(64)
    );
    let mut platform = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    platform.push_str(&format!(
        "workloads:\n  - workload: growth/notes\n    image: {wrapped}\n    original: {original}\n    command: [python3]\n    schedule: \"0 6 * * *\"\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{ hosts: [api.github.com] }}\n"
    ));
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    for (path, text) in [
        (
            "workloads/growth/notes/workload.yaml",
            format!(
                "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: {original}\nrun: {{ schedule: \"0 6 * * *\", finishWithin: 5m }}\nreach: {{ hosts: [api.github.com] }}\nallocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\npass: 1 of 1\n"
            ),
        ),
        (
            "workloads/growth/notes/scenarios/writes-notes/scenario.yaml",
            "kind: Scenario\nversion: v1alpha1\ngoal: Write the release notes\nruns: 1\ncheck: { exitCode: 0 }\n".into(),
        ),
    ] {
        files.insert(path.into(), text.into_bytes());
    }
    files.retain(|path, _| {
        !(path.starts_with("platform/lab/") && path != "platform/lab/platform.yaml")
    });
    for (component, from, to) in at {
        at_version(&mut files, component, from, to);
    }
    let (record, errors) = Snapshot::from_files(files.clone());
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = render(&record, &Name::new("lab").unwrap(), packs, &ArgoCd).unwrap();
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), bytes);
    }
    files
}

/// The gate as `tenir verify` runs it: a revert is judged by being the
/// revision where the change began. It judges with the packs of `next` once
/// the platform of the base or the head follows that release, as the record's
/// workflow picks its image, and with the previous release's before.
fn gate(next: Index) -> Box<GateFn> {
    let follows = tenir_keeper::self_update::this_release(&next);
    Box::new(move |input| {
        let moved = [&input.base.0, &input.head.0].iter().any(|revision| {
            let (record, _) = Snapshot::from_git(input.repository, revision).unwrap();
            record.platforms[&Name::new("lab").unwrap()].release == follows
        });
        let packs = if moved || follows == env!("CARGO_PKG_VERSION") {
            next.clone()
        } else {
            previous_release()
        };
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: tenir_keeper::now(),
        };
        let report = match tenir_packs::gate::judge(
            input.repository,
            &input.base.0,
            &input.head.0,
            asked,
            &packs,
            &|_, _| Vec::new(),
        ) {
            Ok(report) => report,
            Err(summary) => return Gate::Failed { summary },
        };
        if report.passed {
            Gate::Passed
        } else {
            Gate::Failed {
                summary: report.to_text(),
            }
        }
    })
}

type Upgrading = Keeper<LocalHost, GitDir, Applies, Passes>;

fn keeper(dir: &TempDir, passing: &str) -> Upgrading {
    keeper_on(dir, passing, base())
}

fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    }
}

fn keeper_on(dir: &TempDir, passing: &str, files: Files) -> Upgrading {
    keeper_of(Index::builtin().unwrap(), dir, passing, files, None)
}

/// A keeper of the release whose packs these are, with the gate of the same
/// release, on a new record. The checks of the step `fails` fail.
fn keeper_of(
    packs: Index,
    dir: &TempDir,
    passing: &str,
    files: Files,
    fails: Option<&'static str>,
) -> Upgrading {
    let gate = gate(packs.clone());
    let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity(), gate).unwrap();
    keeper_at(host, packs, passing, Passes(fails), Applies::default())
}

fn keeper_at(
    host: LocalHost,
    packs: Index,
    passing: &str,
    checks: Passes,
    argo: Applies,
) -> Upgrading {
    keeper_with(host, packs, passing, checks, argo)
}

/// As `keeper_at`, with any GitOps engine and checker.
fn keeper_with<G, C>(
    host: LocalHost,
    packs: Index,
    passing: &str,
    checks: C,
    argo: G,
) -> Keeper<LocalHost, GitDir, G, C> {
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(Name::new("lab").unwrap(), host, source, packs);
    let inputs = tenir_keeper::plan::Inputs {
        keeper_image: format!("ghcr.io/tenir-dev/tenir:0.4.0@sha256:{}", "1".repeat(64)),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: true,
        today: None,
        also: Vec::new(),
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    };
    keeper
        .with(argo, checks, inputs)
        .with_scenarios(Arc::new(ByImage(passing.into())))
        .with_trials(Arc::new(Wraps))
        .with_runs(Arc::new(OneRunning::default()))
}

/// Ops approve the change the keeper waits on, as the charter asks.
async fn approve(keeper: &Upgrading, number: u64) {
    let open = keeper.host.all_open_changes().await.unwrap();
    let found = open
        .iter()
        .find(|c| c.change.number == number)
        .expect("the change waiting");
    keeper.host.approve(&found.change, "avery").unwrap();
}

async fn head(keeper: &Upgrading) -> Snapshot {
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// The rendered CronJob of `growth/notes`.
fn cronjob(record: &Snapshot) -> String {
    record
        .files
        .iter()
        .filter(|(path, _)| path.starts_with("platform/lab/apps/"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .find(|text| text.contains("kind: CronJob"))
        .expect("the workload's CronJob")
}

fn ax_entry(record: &Snapshot) -> &tenir_record::changelog::ChangelogEntry {
    record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().contains("upgrade-ax"))
        .map(|(_, entry)| entry)
        .expect("the upgrade's changelog entry")
}

#[tokio::test]
async fn an_ax_upgrade_pauses_wraps_proves_switches_and_finishes() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, &"e".repeat(64));
    let lab = Name::new("lab").unwrap();
    assert!(cronjob(&head(&keeper).await).contains("suspend: false"));

    let mut opened = Vec::new();
    let mut waited = Vec::new();
    for _ in 0..80 {
        match keeper.tick().await {
            Status::Opened { title, .. } => {
                let record = head(&keeper).await;
                let platform = &record.platforms[&lab];
                // What a step's change brings is on main once the next
                // step opens.
                if title.ends_with("the server step") || title.ends_with("the switch step") {
                    assert!(platform.paused(), "{title}: the schedules are paused");
                    assert!(cronjob(&record).contains("suspend: true"), "{title}");
                }
                if title.ends_with("the clean step") {
                    assert!(!platform.paused(), "the switch resumes the schedules");
                    let job = cronjob(&record);
                    assert!(job.contains("suspend: false"), "{job}");
                }
                opened.push(title);
            }
            Status::Checking { why, .. } => waited.push(why),
            Status::Idle { .. } => break,
            Status::Failed { error, .. } => panic!("{error}"),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                assert!(
                    format!("{gate:?}").contains("approval from ops"),
                    "{title}: {gate:?}"
                );
                approve(&keeper, change).await;
            }
            _ => {}
        }
    }
    let steps: Vec<&str> = opened
        .iter()
        .filter(|t| t.contains(" ax "))
        .map(|t| t.rsplit(": ").next().unwrap())
        .collect();
    assert_eq!(
        steps,
        [
            "the pause step",
            "the backup-database step",
            "the database step",
            "the server step",
            "the wrap step",
            "the objects step",
            "the prove step",
            "the switch step",
            "the clean step",
            "done"
        ],
        "{opened:#?}"
    );
    assert!(
        waited.iter().any(|w| w.contains("1 runs still running")),
        "the pause waits for the running run: {waited:#?}"
    );

    let record = head(&keeper).await;
    let platform = &record.platforms[&lab];
    let ax = platform.component("ax").unwrap();
    assert_eq!(ax.version, NEW_AX);
    assert!(ax.change.is_none());
    assert!(
        platform.workloads[0]
            .image
            .as_str()
            .ends_with(&"e".repeat(64)),
        "the wrapped image is the placement's own"
    );
    assert!(cronjob(&record).contains("suspend: false"));
    let entry = ax_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let evidence: Vec<&str> = entry
        .steps
        .iter()
        .flat_map(|s| s.checks.iter().map(|c| c.name.as_str()))
        .collect();
    for action in [
        "pause-runs",
        "backup-database",
        "wrap-images",
        "apply-objects",
        "prove-workloads",
        "switch-templates",
        "remove-old",
    ] {
        assert!(evidence.contains(&action), "{action}: {evidence:?}");
    }
    let mismatches = tenir_packs::render::check(&record, &Index::builtin().unwrap(), &ArgoCd);
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// The new server may have changed the database by the time the proof runs,
/// so a failed proof leaves AX's upgrade where it stands, with its backup,
/// and asks ops once.
#[tokio::test]
async fn a_failed_proof_stops_ax_s_upgrade_there_and_asks_ops_once() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(&dir, "no-image-passes");
    let lab = Name::new("lab").unwrap();
    let mut opened = Vec::new();
    for _ in 0..80 {
        match keeper.tick().await {
            Status::Opened { title, .. } => opened.push(title),
            Status::Idle { .. } | Status::HeldBack { .. } => break,
            Status::Failed { error, .. } => panic!("{error}"),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                assert!(
                    format!("{gate:?}").contains("approval from ops"),
                    "{title}: {gate:?}"
                );
                approve(&keeper, change).await;
            }
            _ => {}
        }
    }
    let failed: Vec<&String> = opened
        .iter()
        .filter(|t| t.contains("the prove step failed its checks"))
        .collect();
    assert_eq!(failed.len(), 1, "{opened:#?}");
    assert!(
        !opened.iter().any(|t| t.ends_with("the switch step")),
        "{opened:#?}"
    );

    let record = head(&keeper).await;
    let platform = &record.platforms[&lab];
    let ax = platform.component("ax").unwrap();
    let change = ax.change.as_ref().expect("the upgrade stays under way");
    assert_eq!(change.step.as_str(), "prove", "it stops at the failed step");
    assert_eq!(change.target.as_deref(), Some(NEW_AX));
    assert!(platform.paused(), "the schedules stay paused");
    assert!(
        platform.workloads[0]
            .image
            .as_str()
            .ends_with(&"d".repeat(64)),
        "the workload keeps its image"
    );
    assert!(
        record
            .files
            .contains_key("platform/lab/system/ax/upgrade-backup.yaml"),
        "the backup's Job and volume stay"
    );
    let entry = ax_entry(&record);
    assert_eq!(entry.outcome, None, "nothing is undone");
    let backed_up = entry
        .steps
        .iter()
        .find(|s| s.id.as_str() == "backup-database")
        .expect("the backup step");
    assert_eq!(
        backed_up.result,
        Some(tenir_record::changelog::StepResult::Passed),
        "{backed_up:?}"
    );
    assert!(
        backed_up
            .checks
            .iter()
            .any(|c| c.name == "backup-database" && c.result == CheckResult::Passed),
        "{backed_up:?}"
    );
    let open: Vec<_> = record
        .decisions
        .iter()
        .filter(|(_, d)| d.is_open() && d.owner.to_string() == "ops")
        .collect();
    assert_eq!(
        open.len(),
        1,
        "one decision for ops: {:#?}",
        open.iter()
            .map(|(id, d)| (id.to_string(), d.question.clone()))
            .collect::<Vec<_>>()
    );
}

/// AX's pack with every upgrade step undone by a revert, as it was before
/// its upgrade backed the database up: an upgrade that goes back whole.
fn reverting(ax: &str) -> (String, String) {
    (
        "ax/pack.yaml".to_owned(),
        ax.replace("      undo: restore\n", "      undo: revert\n"),
    )
}

#[tokio::test]
async fn a_failed_proof_of_an_upgrade_that_a_revert_undoes_throughout_goes_back_whole() {
    let dir = TempDir::new().unwrap();
    let packs = Index::builtin_with([reverting(&pack("ax"))]).unwrap();
    let keeper = keeper_of(packs, &dir, "no-image-passes", base(), None);
    let lab = Name::new("lab").unwrap();
    let mut opened = Vec::new();
    for _ in 0..80 {
        match keeper.tick().await {
            Status::Opened { title, .. } => opened.push(title),
            Status::Idle { .. } | Status::HeldBack { .. } => break,
            Status::Failed { error, .. } => panic!("{error}"),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                assert!(
                    format!("{gate:?}").contains("approval from ops"),
                    "{title}: {gate:?}"
                );
                approve(&keeper, change).await;
            }
            _ => {}
        }
    }
    let failed: Vec<&String> = opened
        .iter()
        .filter(|t| t.contains("the prove step failed its checks"))
        .collect();
    assert_eq!(failed.len(), 1, "{opened:#?}");
    assert!(
        !opened.iter().any(|t| t.ends_with("the switch step")),
        "{opened:#?}"
    );

    let record = head(&keeper).await;
    let platform = &record.platforms[&lab];
    let ax = platform.component("ax").unwrap();
    assert_eq!(ax.version, OLD_AX, "AX stays at its old commit");
    assert!(ax.change.is_none(), "the whole upgrade is reverted");
    assert!(!platform.paused());
    assert!(
        platform.workloads[0]
            .image
            .as_str()
            .ends_with(&"d".repeat(64)),
        "the workload keeps its image"
    );
    assert!(
        cronjob(&record).contains("suspend: false"),
        "its schedule runs again"
    );
    for (path, bytes) in base() {
        if path.starts_with("platform/lab/") {
            assert_eq!(
                record.files.get(&path),
                bytes.as_ref(),
                "{path} is back as it was committed"
            );
        }
    }
    let entry = ax_entry(&record);
    assert_eq!(entry.outcome, Some(Outcome::Undone));
    let open: Vec<_> = record
        .decisions
        .iter()
        .filter(|(_, d)| d.is_open() && d.owner.to_string() == "ops")
        .collect();
    assert_eq!(
        open.len(),
        1,
        "one decision for ops: {:#?}",
        open.iter()
            .map(|(id, d)| (id.to_string(), d.question.clone()))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn an_agent_substrate_upgrade_follows_upstream_s_order_and_finishes() {
    follows_upstream_s_order(NEXT, Index::builtin().unwrap()).await;
}

#[tokio::test]
async fn so_does_an_upgrade_to_a_new_minor_release() {
    follows_upstream_s_order("v1.1.0", minor_release()).await;
}

/// The keeper of the release whose `packs` pin Agent Substrate at `to` moves
/// the platform that the previous release built.
async fn follows_upstream_s_order(to: &str, packs: Index) {
    const INSTALL: &str = "platform/lab/system/agent-substrate/install.yaml";
    let components = [("agent-substrate", NEXT, to), ("tenir-workers", NEXT, to)];
    let newer = built(&packs, &components)[INSTALL].clone();
    let files = built_by_the_previous_release();
    let older = files[INSTALL].clone().unwrap();
    assert_ne!(older, newer);
    let dir = TempDir::new().unwrap();
    let keeper = keeper_of(packs.clone(), &dir, &"e".repeat(64), files, None);
    let lab = Name::new("lab").unwrap();
    let mut opened = Vec::new();
    let mut waited = Vec::new();
    for _ in 0..80 {
        let record = head(&keeper).await;
        let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
        let moved = match &substrate.change {
            Some(change) => change.step.as_str() == "installer",
            None => substrate.version == to,
        };
        assert_eq!(
            record.files[INSTALL],
            if moved { newer.clone() } else { older.clone() },
            "the install's Job moves at the last step alone: {:?}",
            substrate.change
        );
        match keeper.tick().await {
            Status::Opened { title, .. } => opened.push(title),
            Status::Idle { .. } => break,
            Status::Failed { error, .. } => panic!("{error}"),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                assert!(
                    format!("{gate:?}").contains("approval from ops"),
                    "{title}: {gate:?}"
                );
                approve(&keeper, change).await;
                waited.push(title);
            }
            _ => {}
        }
    }
    let steps: Vec<&str> = opened
        .iter()
        .filter(|t| t.contains("agent-substrate"))
        .map(|t| t.rsplit(": ").next().unwrap())
        .collect();
    assert_eq!(
        steps,
        [
            "the certificates step",
            "the node-agent step",
            "the pause step",
            "the worker-pools step",
            "the backup step",
            "the api-server step",
            "the controller step",
            "the network step",
            "the sandbox-config step",
            "the rest step",
            "the installer step",
            "done"
        ],
        "{opened:#?}"
    );
    // Ops approve each step. The end alone moves the version, and a move within
    // one minor release is Tenir's to merge.
    let needs_ops: Vec<String> = opened
        .iter()
        .filter(|t| t.ends_with(" step") || to != NEXT)
        .filter(|t| t.contains("agent-substrate"))
        .cloned()
        .collect();
    waited.dedup();
    assert_eq!(waited, needs_ops);
    let record = head(&keeper).await;
    let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
    assert_eq!(substrate.version, to);
    assert!(substrate.change.is_none());
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().contains("agent-substrate"))
        .map(|(_, e)| e)
        .expect("the upgrade's entry");
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let evidence: Vec<&str> = entry
        .steps
        .iter()
        .flat_map(|s| s.checks.iter().map(|c| c.name.as_str()))
        .collect();
    for action in ["pause-runs", "roll-pools", "backup-database"] {
        assert!(evidence.contains(&action), "{action}: {evidence:?}");
    }
    let mismatches = tenir_packs::render::check(&record, &packs, &ArgoCd);
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// What the planner plans for `component` on the record `files`.
fn planned(files: Files, component: &str) -> tenir_keeper::plan::Planned {
    planned_with(files, component, &Index::builtin().unwrap())
}

fn planned_with(files: Files, component: &str, packs: &Index) -> tenir_keeper::plan::Planned {
    let (record, errors) = Snapshot::from_files(
        files
            .into_iter()
            .filter_map(|(path, bytes)| bytes.map(|b| (path, b)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let inputs = tenir_keeper::plan::Inputs {
        keeper_image: format!("ghcr.io/tenir-dev/tenir:0.4.0@sha256:{}", "1".repeat(64)),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: true,
        today: None,
        also: Vec::new(),
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    };
    tenir_keeper::plan::plan(&record, &Name::new("lab").unwrap(), packs, &inputs)
        .components
        .into_iter()
        .find(|p| p.component.name.as_str() == component)
        .unwrap_or_else(|| panic!("no change of {component} is planned"))
}

/// A failed step of an upgrade whose every step undoes by a revert takes the
/// cluster's whole tree back to the commit the upgrade began from; so the
/// keeper never puts the end of the change before it into its first pull
/// request. AX's and Agent Substrate's upgrades, which restore from their
/// backup on, and an install go back a step at a time, and do take that end.
#[test]
fn only_an_upgrade_that_a_revert_undoes_throughout_goes_back_whole() {
    use tenir_keeper::execute::goes_back_whole;
    let reverting = Index::builtin_with([reverting(&pack("ax"))]).unwrap();
    let whole = planned_with(base(), "ax", &reverting);
    assert_eq!(whole.phase, tenir_record::platform::Phase::Upgrade);
    assert!(goes_back_whole(&whole), "{:?}", whole.steps);
    let ax = planned(base(), "ax");
    assert!(!goes_back_whole(&ax), "{:?}", ax.steps);
    let substrate = planned(built_by_the_previous_release(), "agent-substrate");
    assert_eq!(substrate.phase, tenir_record::platform::Phase::Upgrade);
    assert!(!goes_back_whole(&substrate), "{:?}", substrate.steps);
    let mut install = whole;
    install.phase = tenir_record::platform::Phase::Install;
    assert!(!goes_back_whole(&install));
}

/// What the previous release pins of Agent Substrate and of its workers, and
/// what the next one does: the real move of this release. The next versions of
/// AX and of Tenir are made up.
const AT: &str = "v1.0.0";
const NEXT: &str = "v1.0.1";
const NEXT_WORKER: &str = "ateworker-gvisor:v1.0.1@sha256:fd0c6a46";
/// The next release's commit of AX.
const NEXT_AX: &str = "abcdef012345";
const POOL: &str = "platform/lab/system/tenir-workers/workerpool.yaml";

/// The next release of Tenir.
const NEXT_TENIR: &str = "99.0.0";

fn read(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join(path)).unwrap()
}

/// A pack as this release has it.
fn pack(name: &str) -> String {
    read(&format!("packs/{name}/pack.yaml"))
}

/// The previous release's packs: Agent Substrate's and its workers' at `AT`,
/// with the images of that release.
fn previous_release() -> Index {
    let pack = |name: &str| {
        (
            format!("{name}/pack.yaml"),
            read(&format!("suite/packs/previous/{name}/pack.yaml")),
        )
    };
    Index::builtin_with([pack("agent-substrate"), pack("worker-pool")]).unwrap()
}

/// The next release's packs: Agent Substrate and the worker pool both pinned
/// at `NEXT`, as their images come from one release of Agent Substrate, and
/// AX at `NEXT_AX` with `ax`.
fn next_release(ax: bool) -> Index {
    next_packs(ax, false)
}

/// As `next_release`, with `tenir` of a Tenir release of its own.
fn next_packs(ax: bool, tenir: bool) -> Index {
    let mut packs = Vec::new();
    if ax {
        packs.push((
            "ax/pack.yaml".to_owned(),
            pack("ax").replace(NEW_AX, NEXT_AX),
        ));
    }
    if tenir {
        let ours = format!("release: v{}", env!("CARGO_PKG_VERSION"));
        packs.push((
            "tenir/pack.yaml".to_owned(),
            pack("tenir").replace(&ours, &format!("release: v{NEXT_TENIR}")),
        ));
    }
    Index::builtin_with(packs).unwrap()
}

/// The packs of a release after the next, which moves Agent Substrate and its
/// workers to a new minor release, with images of its own.
fn minor_release() -> Index {
    let moved = |name: &str, image: &str| {
        let text = pack(name);
        let (before, after) = text.split_once(&format!("{image}:{NEXT}@sha256:")).unwrap();
        let text = format!("{before}{image}:v1.1.0@sha256:11111111{}", &after[8..])
            .replace(&format!("  release: {NEXT}"), "  release: v1.1.0")
            .replace("agent-substrate: v1.0.x", "agent-substrate: v1.1.x");
        (format!("{name}/pack.yaml"), text)
    };
    Index::builtin_with([
        moved("agent-substrate", "substrate-installer"),
        moved("worker-pool", "ateworker-gvisor"),
    ])
    .unwrap()
}

/// The record that the previous release built, as the next release finds it.
fn built_by_the_previous_release() -> Files {
    let components = [("agent-substrate", NEXT, AT), ("tenir-workers", NEXT, AT)];
    built(&previous_release(), &components)
        .into_iter()
        .map(|(path, bytes)| (path, Some(bytes)))
        .collect()
}

/// The keeper ticks, and ops approve what waits for them, until `until` says
/// so. The titles of what the keeper opened, and the record after each tick.
async fn drive(
    keeper: &Upgrading,
    until: impl Fn(&Status, &Snapshot) -> bool,
) -> (Vec<String>, Vec<Snapshot>) {
    let mut opened = Vec::new();
    let mut records = vec![head(keeper).await];
    for _ in 0..160 {
        let status = keeper.tick().await;
        match &status {
            Status::Opened { title, .. } => opened.push(title.clone()),
            Status::Failed { error, .. } => panic!("after {opened:#?}: {error}"),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                assert!(
                    format!("{gate:?}").contains("approval from ops"),
                    "{title}: {gate:?}"
                );
                approve(keeper, *change).await;
            }
            _ => {}
        }
        let record = head(keeper).await;
        let done = until(&status, &record);
        records.push(record);
        if done {
            return (opened, records);
        }
    }
    panic!("the keeper is still at it: {opened:#?}");
}

fn idle(status: &Status, _: &Snapshot) -> bool {
    matches!(status, Status::Idle { .. })
}

/// The version that the record has `component` at, and its change's step.
fn at(record: &Snapshot, component: &str) -> (String, Option<String>) {
    let found = record.platforms[&Name::new("lab").unwrap()]
        .component(component)
        .unwrap();
    (
        found.version.clone(),
        found.change.as_ref().map(|c| c.step.to_string()),
    )
}

/// Every file of a component in the record.
fn files_of(record: &Snapshot, component: &str) -> BTreeMap<String, Vec<u8>> {
    let dir = format!("platform/lab/system/{component}/");
    record
        .files
        .iter()
        .filter(|(path, _)| path.starts_with(&dir))
        .map(|(path, bytes)| (path.clone(), bytes.clone()))
        .collect()
}

/// A release moves Agent Substrate and its workers together. The workers move
/// at Agent Substrate's own step for them: after the node agent, which a
/// worker may not be newer than, and before the API server, which may not be
/// newer than a worker.
#[tokio::test]
async fn a_release_moves_agent_substrate_and_its_workers_together() {
    let dir = TempDir::new().unwrap();
    let packs = next_release(false);
    let keeper = keeper_of(
        packs.clone(),
        &dir,
        &"e".repeat(64),
        built_by_the_previous_release(),
        None,
    );
    let (opened, records) = drive(&keeper, idle).await;
    let moves: Vec<&str> = opened
        .iter()
        .filter(|t| t.starts_with("Move "))
        .map(String::as_str)
        .collect();
    let title = |step: &str| format!("Move agent-substrate {NEXT}: {step}");
    let steps: Vec<String> = [
        "the certificates step",
        "the node-agent step",
        "the pause step",
        "the worker-pools step",
        "the backup step",
        "the api-server step",
        "the controller step",
        "the network step",
        "the sandbox-config step",
        "the rest step",
        "the installer step",
        "done",
    ]
    .iter()
    .map(|s| title(s))
    .collect();
    assert_eq!(moves, steps, "{opened:#?}");

    let before = records.first().unwrap();
    let mut saw = Vec::new();
    for record in &records {
        let (substrate, step) = at(record, "agent-substrate");
        let moved = match step.as_deref() {
            None => substrate == NEXT,
            Some(step) => !["certificates", "node-agent", "pause"].contains(&step),
        };
        assert_eq!(
            at(record, "tenir-workers"),
            (if moved { NEXT } else { AT }.to_owned(), None),
            "with Agent Substrate at {step:?}"
        );
        if !moved {
            assert_eq!(
                files_of(record, "tenir-workers"),
                files_of(before, "tenir-workers"),
                "{step:?}: what is not being moved keeps its bytes"
            );
        }
        let pool = String::from_utf8_lossy(&record.files[POOL]).into_owned();
        assert_eq!(pool.contains(NEXT_WORKER), moved, "{step:?}: {pool}");
        assert_eq!(
            pool.contains(&format!("tenir.dev/rolled-for: agent-substrate {NEXT}")),
            moved,
            "{step:?}: {pool}"
        );
        assert_eq!(files_of(record, "ax"), files_of(before, "ax"), "{step:?}");
        saw.push(step);
    }
    assert!(saw.contains(&Some("worker-pools".to_owned())), "{saw:?}");

    // The record alone builds both at the new release.
    let end = records.last().unwrap();
    assert_eq!(at(end, "agent-substrate"), (NEXT.to_owned(), None));
    let mut alone = end.clone();
    alone
        .files
        .retain(|p, _| !p.starts_with("platform/lab/") || p == "platform/lab/platform.yaml");
    let tree = render(&alone, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap();
    for (path, bytes) in &tree.files {
        assert_eq!(end.files.get(&path.to_string()), Some(bytes), "{path}");
    }
    let generated = end
        .files
        .keys()
        .filter(|p| p.starts_with("platform/lab/") && *p != "platform/lab/platform.yaml")
        .count();
    assert_eq!(generated, tree.files.len());
    let notes = String::from_utf8_lossy(&end.files["platform/lab/REBUILD.md"]).into_owned();
    for line in [
        format!("### agent-substrate {NEXT} (agent-substrate pack)"),
        format!("### tenir-workers {NEXT} (worker-pool pack)"),
    ] {
        assert!(notes.contains(&line), "{line}: {notes}");
    }
}

/// The whole way: Tenir moves itself to a release that moves Agent Substrate
/// and its workers, then the new keeper moves them. Three judge every change
/// with the new release's packs while the record still runs the old versions:
/// the keeper that renders it, the gate on its pull request, and the keeper
/// that judges main's commits before Argo CD applies them.
#[tokio::test]
async fn tenir_moves_first_to_a_release_that_moves_the_platform() {
    let dir = TempDir::new().unwrap();
    let lab = Name::new("lab").unwrap();
    let next = next_packs(false, true);
    let host = LocalHost::create(
        dir.path(),
        &built_by_the_previous_release(),
        "tenir[bot]",
        identity(),
        gate(next.clone()),
    )
    .unwrap();
    let argo = Applies(Arc::new(Mutex::new(Some(host.head().await.unwrap().0))));
    let image = format!(
        "ghcr.io/tenir-dev/tenir:{NEXT_TENIR}@sha256:{}",
        "2".repeat(64)
    );
    let run = |host, packs| {
        let mut keeper = keeper_at(
            host,
            packs,
            &"e".repeat(64),
            Passes::default(),
            argo.clone(),
        )
        .with_releases(Arc::new(Out(vec![Release {
            version: NEXT_TENIR.into(),
            image: image.clone(),
        }])));
        keeper.inputs.also = vec!["tenir".into()];
        keeper.judge = Some(Judge::offline());
        keeper
    };
    let old = run(host, previous_release());
    let (opened, _) = drive(
        &old,
        |status, _| matches!(status, Status::Checking { why, .. } if why.contains("whose keeper continues")),
    )
    .await;
    assert_eq!(
        opened.last().map(String::as_str),
        Some(format!("Move tenir v{NEXT_TENIR}: the image step").as_str()),
        "{opened:#?}"
    );

    // The keeper restarts on the new release, on the same record.
    let host = LocalHost::open(dir.path(), "tenir[bot]", identity(), gate(next.clone())).unwrap();
    let mut new = run(host, next.clone());
    new.inputs.keeper_image = image.clone();
    let (opened, records) = drive(&new, idle).await;
    let of = |component: &str, version: &str, step: &str| {
        format!("Move {component} {version}: the {step} step")
    };
    let mut moves = vec![of("tenir", &format!("v{NEXT_TENIR}"), "keeper")];
    for step in [
        "certificates",
        "node-agent",
        "pause",
        "worker-pools",
        "backup",
        "api-server",
        "controller",
        "network",
        "sandbox-config",
        "rest",
        "installer",
    ] {
        moves.push(of("agent-substrate", NEXT, step));
    }
    moves.push(format!("Move agent-substrate {NEXT}: done"));
    let opened: Vec<String> = opened
        .into_iter()
        .filter(|t| t.starts_with("Move "))
        .collect();
    assert_eq!(opened, moves);

    // Tenir has moved and Agent Substrate has not: the record says so, and
    // the files are those that ran.
    let before = records.first().unwrap();
    let between: Vec<&Snapshot> = records
        .iter()
        .filter(|r| {
            r.platforms[&lab].release == NEXT_TENIR
                && at(r, "agent-substrate") == (AT.to_owned(), None)
        })
        .collect();
    assert!(!between.is_empty());
    for record in between {
        for waits in ["agent-substrate", "tenir-workers", "ax"] {
            assert_eq!(files_of(record, waits), files_of(before, waits), "{waits}");
        }
    }
    for record in &records {
        let (substrate, step) = at(record, "agent-substrate");
        let moved = match step.as_deref() {
            None => substrate == NEXT,
            Some(step) => !["certificates", "node-agent", "pause"].contains(&step),
        };
        let pool = if moved { NEXT } else { AT };
        assert_eq!(at(record, "tenir-workers").0, pool, "{step:?}");
    }
    let head_now = new.host.head().await.unwrap().0;
    assert_eq!(
        argo.at(),
        Some(head_now.clone()),
        "every commit was accepted"
    );
    let end = records.last().unwrap();
    assert_eq!(at(end, "tenir"), (format!("v{NEXT_TENIR}"), None));
    assert!(tenir_packs::render::check(end, &next, &ArgoCd).is_empty());
}

/// The charter's registry as the keeper looks in it: every image is there
/// but those whose name holds one of `missing`, and none can be looked for
/// while `unreadable` says why. It keeps what it was asked, in order.
#[derive(Default)]
struct Registry {
    missing: Mutex<Vec<&'static str>>,
    unreadable: Mutex<Option<&'static str>>,
    asked: Mutex<Vec<String>>,
}

impl Registry {
    fn missing(names: &[&'static str]) -> Arc<Self> {
        let registry = Self::default();
        *registry.missing.lock().unwrap() = names.to_vec();
        Arc::new(registry)
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl tenir_keeper::images::Images for Registry {
    fn held<'a>(
        &'a self,
        image: &'a str,
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::images::Held> + Send + 'a>> {
        use tenir_keeper::images::Held;
        self.asked.lock().unwrap().push(image.to_owned());
        let held = if let Some(why) = *self.unreadable.lock().unwrap() {
            Held::Unknown(why.to_owned())
        } else if self
            .missing
            .lock()
            .unwrap()
            .iter()
            .any(|name| image.contains(name))
        {
            Held::Missing
        } else {
            Held::There
        };
        Box::pin(async move { held })
    }
}

/// The images the plan pins, as the keeper looks for them in the charter's
/// registry.
async fn copies(keeper: &Upgrading) -> Vec<String> {
    let plan = tenir_keeper::plan::plan(
        &head(keeper).await,
        &Name::new("lab").unwrap(),
        &next_release(false),
        &keeper.inputs,
    );
    plan.copies.into_iter().map(|copy| copy.to).collect()
}

/// An upgrade's first pull request waits until the charter's registry holds
/// every image the plan pins. Meanwhile the keeper opens nothing, and says
/// which images are missing and how to copy them; once they are there, the
/// upgrade starts.
#[tokio::test]
async fn an_upgrade_waits_for_its_images_and_says_which_are_missing() {
    let dir = TempDir::new().unwrap();
    let registry = Registry::missing(&["/atelet:", "/ateworker-gvisor:"]);
    let keeper = keeper_of(
        next_release(false),
        &dir,
        &"e".repeat(64),
        built_by_the_previous_release(),
        None,
    )
    .with_images(registry.clone());
    let copies = copies(&keeper).await;
    assert_eq!(
        copies.len(),
        12,
        "Agent Substrate's eleven and its workers' one"
    );
    assert!(
        copies
            .iter()
            .all(|c| c.starts_with("ghcr.io/acme/agents/") && c.contains("@sha256:")),
        "{copies:#?}"
    );
    for _ in 0..2 {
        let status = keeper.tick().await;
        let Status::AwaitingImages {
            change,
            missing,
            why,
        } = &status
        else {
            panic!("{status:?}");
        };
        assert_eq!(change, &format!("agent-substrate {NEXT}"));
        assert_eq!(missing.len(), 2, "{missing:#?}");
        for said in [
            "2 of the 12 images",
            "not in ghcr.io/acme/agents",
            "atelet:v1.0.1 and ateworker-gvisor:v1.0.1",
            "tenir copy-images --to ghcr.io/acme/agents",
        ] {
            assert!(why.contains(said), "{said}: {why}");
        }
        assert!(
            keeper.host.all_open_changes().await.unwrap().is_empty(),
            "nothing opens while images are missing"
        );
    }
    assert_eq!(
        registry.asked(),
        [copies.clone(), copies].concat(),
        "each tick looks for every image the plan pins"
    );

    registry.missing.lock().unwrap().clear();
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. }
            if *title == format!("Move agent-substrate {NEXT}: the certificates step")),
        "{status:?}"
    );
}

/// An image the keeper cannot look for is never taken as there: a registry
/// that refuses the keeper holds the upgrade back. The keeper stops looking
/// at the first such image, as one it cannot reach takes as long for each.
#[tokio::test]
async fn an_upgrade_waits_while_the_registry_cannot_be_read() {
    let dir = TempDir::new().unwrap();
    let registry = Registry::missing(&[]);
    *registry.unreadable.lock().unwrap() = Some("ghcr.io refused the keeper's credentials");
    let keeper = keeper_of(
        next_release(false),
        &dir,
        &"e".repeat(64),
        built_by_the_previous_release(),
        None,
    )
    .with_images(registry.clone());
    let copies = copies(&keeper).await;
    let status = keeper.tick().await;
    let Status::AwaitingImages { missing, why, .. } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(missing, &copies, "none is known to be there");
    assert!(
        why.contains("could not look for") && why.contains("refused the keeper's credentials"),
        "{why}"
    );
    assert_eq!(registry.asked(), copies[..1]);
    assert!(keeper.host.all_open_changes().await.unwrap().is_empty());
}

/// As on GKE, the copy of a release is not over when the new keeper takes
/// over. Tenir's own move needs no other image, so it goes on and ends
/// alone; the move of Agent Substrate waits and says why, then runs whole
/// once the images are in.
#[tokio::test]
async fn the_new_keeper_moves_the_platform_once_the_release_s_images_are_in() {
    let dir = TempDir::new().unwrap();
    let next = next_packs(false, true);
    let host = LocalHost::create(
        dir.path(),
        &built_by_the_previous_release(),
        "tenir[bot]",
        identity(),
        gate(next.clone()),
    )
    .unwrap();
    let argo = Applies(Arc::new(Mutex::new(Some(host.head().await.unwrap().0))));
    let image = format!(
        "ghcr.io/tenir-dev/tenir:{NEXT_TENIR}@sha256:{}",
        "2".repeat(64)
    );
    let registry = Registry::missing(&["/atelet:"]);
    let run = |host, packs| {
        let mut keeper = keeper_at(
            host,
            packs,
            &"e".repeat(64),
            Passes::default(),
            argo.clone(),
        )
        .with_releases(Arc::new(Out(vec![Release {
            version: NEXT_TENIR.into(),
            image: image.clone(),
        }])))
        .with_images(registry.clone());
        keeper.inputs.also = vec!["tenir".into()];
        keeper.judge = Some(Judge::offline());
        keeper
    };
    let old = run(host, previous_release());
    let (opened, _) = drive(
        &old,
        |status, _| matches!(status, Status::Checking { why, .. } if why.contains("whose keeper continues")),
    )
    .await;
    assert_eq!(
        opened.last().map(String::as_str),
        Some(format!("Move tenir v{NEXT_TENIR}: the image step").as_str()),
        "{opened:#?}"
    );
    assert_eq!(
        registry.asked(),
        Vec::<String>::new(),
        "the old release plans no image of the new one"
    );

    let host = LocalHost::open(dir.path(), "tenir[bot]", identity(), gate(next.clone())).unwrap();
    let mut new = run(host, next.clone());
    new.inputs.keeper_image = image.clone();
    let (opened, records) = drive(&new, |status, _| {
        matches!(status, Status::AwaitingImages { .. })
    })
    .await;
    let opened: Vec<String> = opened
        .into_iter()
        .filter(|t| t.starts_with("Move "))
        .collect();
    assert_eq!(
        opened,
        [
            format!("Move tenir v{NEXT_TENIR}: the keeper step"),
            format!("Move tenir v{NEXT_TENIR}: done"),
        ],
        "Tenir's move ends alone, without the next change's first step"
    );
    let end = records.last().unwrap();
    assert_eq!(at(end, "tenir"), (format!("v{NEXT_TENIR}"), None));
    assert_eq!(at(end, "agent-substrate"), (AT.to_owned(), None));
    let status = new.tick().await;
    let Status::AwaitingImages { change, why, .. } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(change, &format!("agent-substrate {NEXT}"));
    assert!(why.contains("1 of the 12 images"), "{why}");
    assert!(why.contains("atelet:v1.0.1"), "{why}");

    registry.missing.lock().unwrap().clear();
    let (opened, _) = drive(&new, idle).await;
    let opened: Vec<String> = opened
        .into_iter()
        .filter(|t| t.starts_with("Move "))
        .collect();
    assert_eq!(
        opened.first().map(String::as_str),
        Some(format!("Move agent-substrate {NEXT}: the certificates step").as_str()),
        "{opened:#?}"
    );
    assert_eq!(
        opened.last().map(String::as_str),
        Some(format!("Move agent-substrate {NEXT}: done").as_str()),
        "{opened:#?}"
    );
}

/// While the record waits for the new versions, someone in ops brings in one
/// that neither the release pins nor the record runs, with files that say so,
/// in a pull request, and then straight on main. The gate and the keeper that
/// judges main refuse it, whoever approves.
#[tokio::test]
async fn a_hand_edit_brings_in_no_version_while_components_wait() {
    let dir = TempDir::new().unwrap();
    let packs = next_release(true);
    let mut keeper = keeper_of(
        packs.clone(),
        &dir,
        &"e".repeat(64),
        built_by_the_previous_release(),
        None,
    );
    let first = keeper.host.head().await.unwrap().0;
    *keeper.gitops.0.lock().unwrap() = Some(first);
    keeper.judge = Some(Judge::offline());
    keeper.ask_again_for = std::time::Duration::ZERO;
    let record = head(&keeper).await;
    for (component, from, to) in [
        ("tenir-workers", AT, "v9.9.9"),
        ("tenir-workers", AT, "v0.9.0"),
        ("ax", NEW_AX, "0123456789ab"),
    ] {
        let mut files = Files::new();
        const PLATFORM: &str = "platform/lab/platform.yaml";
        let text = String::from_utf8(record.files[PLATFORM].clone()).unwrap();
        let start = text.find(&format!("  - name: {component}\n")).unwrap();
        let edited = format!("{}{}", &text[..start], text[start..].replacen(from, to, 1));
        files.insert(PLATFORM.into(), Some(edited.into_bytes()));
        for (path, bytes) in files_of(&record, component) {
            let text = String::from_utf8(bytes).unwrap().replace(from, to);
            files.insert(path, Some(text.into_bytes()));
        }
        let change = NewChange {
            branch: format!("by-hand-{component}-{to}").replace('.', "-"),
            title: format!("{component} {to}"),
            body: String::new(),
            files,
        };
        let opened = keeper.host.open_change_as(change.clone(), "avery").unwrap();
        keeper.host.approve(&opened, "avery").unwrap();
        let open = keeper.host.all_open_changes().await.unwrap();
        let found = open
            .iter()
            .find(|c| c.change.number == opened.number)
            .unwrap();
        let Gate::Failed { summary } = &found.gate else {
            panic!("{component} {to}: {:?}", found.gate);
        };
        assert!(
            summary.contains("cannot be rendered") && summary.contains(&format!("is at {to}")),
            "{summary}"
        );

        // Straight on main: what brought it is judged the same.
        let applied = keeper.host.head().await.unwrap().0;
        push(&keeper, &change.files);
        let pushed = keeper.host.head().await.unwrap().0;
        let brought = tenir_githost::Brought {
            actor: "avery".into(),
            pushers: Some(vec!["avery".into()]),
            approvals: vec!["avery".into()],
            at: None,
            change: None,
            from: None,
            made_on: None,
        };
        let refused = Judge::offline()
            .judge(
                keeper.host.repository(),
                &applied,
                &[],
                &pushed,
                Some(&brought),
                &packs,
            )
            .unwrap_err();
        assert!(refused.contains("cannot be rendered"), "{refused}");
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::Failed { .. }),
            "{component} {to}: {status:?}"
        );
        assert_eq!(keeper.gitops.at(), Some(applied), "{component} {to}");
        // The next case starts from the record as it was.
        push(&keeper, &files_back(&record, &change.files));
    }
}

/// Commits `files` straight to main.
fn push(keeper: &Upgrading, files: &Files) {
    let clone = TempDir::new().unwrap();
    let work = tenir_githost::repo::Workdir::clone(
        keeper.host.repository().to_str().unwrap(),
        &clone.path().join("work"),
        identity(),
    )
    .unwrap();
    work.checkout("main").unwrap();
    work.commit(files, "By hand").unwrap();
    work.push("main").unwrap();
}

/// The keeper renders nothing for a waiting component either: what would need
/// a render is an error, and a platform that says one thing with files that
/// say another never leaves the keeper.
#[tokio::test]
async fn the_keeper_renders_no_change_of_a_waiting_component() {
    let dir = TempDir::new().unwrap();
    let packs = next_release(false);
    let keeper = keeper_of(
        packs.clone(),
        &dir,
        &"e".repeat(64),
        built_by_the_previous_release(),
        None,
    );
    let record = head(&keeper).await;
    let lab = Name::new("lab").unwrap();
    let files = |edit: &dyn Fn(&mut Component)| {
        let mut platform = record.platforms[&lab].clone();
        let workers = platform
            .components
            .iter_mut()
            .find(|c| c.name.as_str() == "tenir-workers")
            .unwrap();
        edit(workers);
        tenir_keeper::execute::platform_files(&record, &lab, &packs, &platform)
    };
    assert!(files(&|_| {}).is_ok());
    let resized = files(&|c| {
        c.parameters
            .insert("size".into(), tenir_record::platform::Parameter::Number(9));
    });
    assert!(resized.unwrap_err().contains(&format!("is at {AT}")));
    let other = files(&|c| c.version = "v9.9.9".into());
    assert!(other.unwrap_err().contains("is at v9.9.9"));
}

/// The charter pins the workers while Agent Substrate's upgrade is under way:
/// it stops before the step that would move them, and goes on once the pin is
/// gone.
#[tokio::test]
async fn a_pin_of_the_workers_stops_the_upgrade_before_their_step() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper_of(
        next_release(false),
        &dir,
        &"e".repeat(64),
        built_by_the_previous_release(),
        None,
    );
    let at_the = |step: &'static str| {
        move |_: &Status, record: &Snapshot| {
            at(record, "agent-substrate").1.as_deref() == Some(step)
        }
    };
    drive(&keeper, at_the("node-agent")).await;
    let record = head(&keeper).await;
    let pin: Files = pinned("worker-pool", AT)
        .into_iter()
        .filter(|(path, _)| path.starts_with("charter/"))
        .collect();
    push(&keeper, &pin);
    let stopped = |status: &Status, _: &Snapshot| matches!(status, Status::Checking { why, .. } if why.contains(&format!("the charter pins it at {AT}")));
    let (_, records) = drive(&keeper, stopped).await;
    let end = records.last().unwrap();
    assert_eq!(at(end, "agent-substrate").1.as_deref(), Some("pause"));
    assert_eq!(at(end, "tenir-workers").0, AT);
    push(&keeper, &files_back(&record, &pin));
    let (_, records) = drive(&keeper, idle).await;
    let end = records.last().unwrap();
    assert_eq!(at(end, "agent-substrate"), (NEXT.to_owned(), None));
    assert_eq!(at(end, "tenir-workers"), (NEXT.to_owned(), None));
}

/// The files of a change as `record` has them.
fn files_back(record: &Snapshot, files: &Files) -> Files {
    files
        .keys()
        .map(|path| (path.clone(), record.files.get(path).cloned()))
        .collect()
}

/// A step of Agent Substrate's that fails stays where it is, for ops: the
/// workers have moved, the rest has not, and nothing else is rendered. An undo
/// brings back the tree of the commit the move began from, and the gate takes
/// it once ops approve.
#[tokio::test]
async fn an_undo_in_the_middle_brings_back_both() {
    let dir = TempDir::new().unwrap();
    let packs = next_release(true);
    let keeper = keeper_of(
        packs,
        &dir,
        &"e".repeat(64),
        built_by_the_previous_release(),
        Some("api-server"),
    );
    let began = head(&keeper).await;
    let held = |status: &Status, _: &Snapshot| matches!(status, Status::HeldBack { .. });
    let (_, records) = drive(&keeper, held).await;
    let stopped = records.last().unwrap();
    assert_eq!(
        at(stopped, "agent-substrate"),
        (AT.to_owned(), Some("api-server".to_owned()))
    );
    assert_eq!(at(stopped, "tenir-workers"), (NEXT.to_owned(), None));
    assert_eq!(files_of(stopped, "ax"), files_of(&began, "ax"));
    assert_eq!(
        stopped.decisions.values().filter(|d| d.is_open()).count(),
        1
    );

    let tree = |record: &Snapshot| -> Files {
        record
            .files
            .iter()
            .filter(|(path, _)| path.starts_with("platform/lab/"))
            .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
            .collect()
    };
    let mut files: Files = tree(stopped).into_keys().map(|path| (path, None)).collect();
    files.extend(tree(&began));
    let change = NewChange {
        branch: "tenir/undo".into(),
        title: "Back to where the move began".into(),
        body: String::new(),
        files,
    };
    let opened = keeper.host.open_change(change).await.unwrap();
    keeper.host.approve(&opened, "avery").unwrap();
    let open = keeper.host.all_open_changes().await.unwrap();
    let found = open
        .iter()
        .find(|c| c.change.number == opened.number)
        .unwrap();
    assert_eq!(found.gate, Gate::Passed, "{:?}", found.gate);
    keeper.host.merge(&found.change).await.unwrap();
    let back = head(&keeper).await;
    assert_eq!(tree(&back), tree(&began));
    // The decision holds the next try back, and nothing breaks meanwhile.
    let status = keeper.tick().await;
    assert!(!matches!(status, Status::Failed { .. }), "{status:?}");
    assert_eq!(tree(&head(&keeper).await), tree(&began));
}

/// AX moves after them in the same release. When the proof of an AX whose
/// every step a revert undoes fails, its whole upgrade goes back: AX is as it
/// was, the others stay where they moved to.
#[tokio::test]
async fn a_failed_ax_upgrade_in_the_same_release_goes_back_alone() {
    let dir = TempDir::new().unwrap();
    let packs = Index::builtin_with([reverting(&pack("ax").replace(NEW_AX, NEXT_AX))]).unwrap();
    let keeper = keeper_of(
        packs.clone(),
        &dir,
        "no image passes",
        built_by_the_previous_release(),
        None,
    );
    let began = head(&keeper).await;
    let (opened, records) = drive(&keeper, |_, record| {
        record
            .changelog
            .values()
            .any(|e| e.outcome == Some(Outcome::Undone))
    })
    .await;
    let place = |title: String| opened.iter().position(|t| *t == title).unwrap();
    assert!(
        place(format!("Move agent-substrate {NEXT}: done"))
            < place(format!("Move ax {NEXT_AX}: the pause step")),
        "{opened:#?}"
    );
    let end = records.last().unwrap();
    assert_eq!(at(end, "agent-substrate"), (NEXT.to_owned(), None));
    assert_eq!(at(end, "tenir-workers"), (NEXT.to_owned(), None));
    assert_eq!(at(end, "ax"), (NEW_AX.to_owned(), None));
    assert_eq!(files_of(end, "ax"), files_of(&began, "ax"));
    // While AX waits, the notes apply its objects with the CLI of the AX
    // there.
    let waiting: Vec<&Snapshot> = records
        .iter()
        .filter(|r| at(r, "ax") == (NEW_AX.to_owned(), None))
        .collect();
    assert!(waiting.len() > 10, "{}", waiting.len());
    for record in waiting {
        let notes = String::from_utf8_lossy(&record.files["platform/lab/REBUILD.md"]);
        assert!(notes.contains(&format!("/ax-cli:{NEW_AX}@")), "{notes}");
        assert!(!notes.contains(&format!("/ax-cli:{NEXT_AX}@")), "{notes}");
    }
    let tree = render(end, &Name::new("lab").unwrap(), &packs, &ArgoCd).unwrap();
    for (path, bytes) in files_of(end, "ax") {
        assert_eq!(
            tree.files
                .iter()
                .find(|(p, _)| p.to_string() == path)
                .map(|(_, b)| b),
            Some(&bytes),
            "{path}"
        );
    }
}

/// `built_by_the_previous_release`, with the charter pinning a component.
fn pinned(pack: &str, version: &str) -> Files {
    let mut files = built_by_the_previous_release();
    let (path, text) = files
        .iter()
        .find(|(path, _)| path.starts_with("charter/"))
        .map(|(path, bytes)| {
            let text = String::from_utf8(bytes.clone().unwrap()).unwrap();
            (path.clone(), text)
        })
        .unwrap();
    assert!(!text.contains("\npins:"), "{text}");
    let text = format!("{text}pins:\n  - {{ component: {pack}, version: {version} }}\n");
    files.insert(path, Some(text.into_bytes()));
    files
}

/// Upstream forbids a worker newer than its node agent, and an API server
/// newer than a worker. So a pin of either holds both, and nothing fails.
#[tokio::test]
async fn neither_moves_without_the_other() {
    for pack in ["agent-substrate", "worker-pool"] {
        let dir = TempDir::new().unwrap();
        let keeper = keeper_of(
            next_release(true),
            &dir,
            &"e".repeat(64),
            pinned(pack, AT),
            None,
        );
        let (opened, records) = drive(&keeper, idle).await;
        assert!(
            !opened.iter().any(|t| t.starts_with("Move ")),
            "{pack} pinned: {opened:#?}"
        );
        let end = records.last().unwrap();
        for component in ["agent-substrate", "tenir-workers"] {
            assert_eq!(at(end, component), (AT.to_owned(), None), "{pack}");
        }
        assert_eq!(at(end, "ax"), (NEW_AX.to_owned(), None), "{pack} pinned");
    }
}

/// While the charter pins AX at its old commit, no image is wrapped for the
/// new one: a new workload waits, and the status says why.
#[tokio::test]
async fn no_workload_is_placed_on_an_ax_that_waits() {
    let dir = TempDir::new().unwrap();
    let mut files = pinned("ax", NEW_AX);
    for path in [
        "workloads/growth/notes/workload.yaml",
        "workloads/growth/notes/scenarios/writes-notes/scenario.yaml",
    ] {
        let copy = files[path].clone();
        files.insert(path.replace("/notes/", "/more-notes/"), copy);
    }
    let keeper = keeper_of(next_release(true), &dir, &"e".repeat(64), files, None);
    let waits = |status: &Status, _: &Snapshot| matches!(status, Status::Materialising { why, .. } if why.contains("AX is at"));
    let (opened, records) = drive(&keeper, waits).await;
    assert!(
        !opened.iter().any(|t| t.starts_with("Place ")),
        "{opened:#?}"
    );
    let end = records.last().unwrap();
    assert_eq!(at(end, "agent-substrate").0, NEXT, "the rest moves");
    assert_eq!(at(end, "tenir-workers").0, NEXT);
    assert_eq!(at(end, "ax"), (NEW_AX.to_owned(), None));
}

/// Argo CD as it treats Jobs. It applies the commit it is pinned to, and
/// main when it is pinned to none. Every Job carries
/// `Force=true,Replace=true` and Tenir's applications sync only what is out
/// of sync, so a Job runs when Argo CD creates it: when it was missing, or
/// when its manifest changed. One that a revision leaves out is deleted, and
/// one whose manifest stays the same keeps how it ended.
#[derive(Clone)]
struct RunsJobs {
    argo: Applies,
    repository: PathBuf,
    jobs: Arc<Mutex<OnCluster>>,
}

/// The Jobs on the cluster, by `<namespace>/<name>`.
#[derive(Default)]
struct OnCluster {
    /// Their manifests.
    manifests: BTreeMap<String, String>,
    /// How many times each ran.
    runs: BTreeMap<String, u32>,
}

impl RunsJobs {
    fn new(repository: &Path) -> Self {
        Self {
            argo: Applies::default(),
            repository: repository.to_owned(),
            jobs: Arc::default(),
        }
    }

    /// How many times the Job `<namespace>/<name>` ran.
    fn runs(&self, job: &str) -> u32 {
        self.jobs
            .lock()
            .unwrap()
            .runs
            .get(job)
            .copied()
            .unwrap_or(0)
    }

    /// Argo CD syncs `revision`: it creates the Jobs that are missing or
    /// whose manifest changed, and deletes those the revision leaves out.
    fn sync(&self, revision: &str) {
        let (record, _) = Snapshot::from_git(&self.repository, revision).unwrap();
        let mut now = BTreeMap::new();
        for (path, bytes) in &record.files {
            if !path.starts_with("platform/lab/system/") {
                continue;
            }
            let text = String::from_utf8_lossy(bytes);
            let documents: Vec<serde_json::Value> =
                serde_saphyr::from_multiple(&text).unwrap_or_default();
            for job in documents.iter().filter(|d| d["kind"] == "Job") {
                let name = format!(
                    "{}/{}",
                    job["metadata"]["namespace"].as_str().unwrap_or_default(),
                    job["metadata"]["name"].as_str().unwrap_or_default()
                );
                now.insert(name, job.to_string());
            }
        }
        let mut jobs = self.jobs.lock().unwrap();
        for (name, manifest) in &now {
            if jobs.manifests.get(name) != Some(manifest) {
                *jobs.runs.entry(name.clone()).or_default() += 1;
            }
        }
        jobs.manifests = now;
    }
}

impl GitOpsEngine for RunsJobs {
    async fn applied(&self, app: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        let applies = self.argo.at().unwrap_or_else(|| revision.to_owned());
        self.sync(&applies);
        self.argo.applied(app, revision).await
    }

    async fn target(&self, app: &AppRef) -> Result<Target, tenir_cluster::Error> {
        self.argo.target(app).await
    }

    async fn pin(&self, app: &AppRef, revision: &str) -> Result<(), tenir_cluster::Error> {
        self.argo.pin(app, revision).await
    }
}

/// The network step's Job fails for good on each of its first `fails`
/// runs, and completes on the next. Every other step passes.
struct NetworkFails {
    cluster: RunsJobs,
    fails: u32,
}

const NETWORK_JOB: &str = "tenir-install/agent-substrate-upgrade-network";

impl Checker for NetworkFails {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        let runs = self.cluster.runs(NETWORK_JOB);
        let (result, evidence) = match step.id.as_str() {
            "network" if runs <= self.fails => (
                CheckResult::Failed,
                format!("{NETWORK_JOB} failed: 3 of 3 tries failed, run {runs}"),
            ),
            "network" => (
                CheckResult::Passed,
                format!("{NETWORK_JOB} completed, run {runs}"),
            ),
            _ => (CheckResult::Passed, "ready".to_owned()),
        };
        vec![CheckRecord {
            name: format!("{}-moved", step.id),
            result,
            at: now(),
            evidence,
        }]
    }
}

/// Ops answer the open decision whose cause ends with `/<step>`, on main.
fn answer_open(host: &LocalHost, record: &Snapshot, step: &str, option: &str) -> String {
    let (id, _) = record
        .decisions
        .iter()
        .find(|(_, d)| d.is_open() && d.cause.ends_with(&format!("/{step}")))
        .unwrap_or_else(|| panic!("an open decision about the {step} step"));
    let path = format!("decisions/{id}.yaml");
    let text = String::from_utf8(record.files[&path].clone()).unwrap();
    let clone = TempDir::new().unwrap();
    let ops = Identity {
        name: "avery".into(),
        email: "avery@example.test".into(),
    };
    let work = tenir_githost::repo::Workdir::clone(
        host.repository().to_str().unwrap(),
        &clone.path().join("work"),
        ops,
    )
    .unwrap();
    work.checkout("main").unwrap();
    let answered = format!(
        "{text}answer: {{ option: {option}, by: avery, at: {} }}\n",
        now()
    );
    work.commit(
        &BTreeMap::from([(path, Some(answered.into_bytes()))]),
        "ops answer",
    )
    .unwrap();
    work.push("main").unwrap();
    id.to_string()
}

/// A step whose Job failed for good runs again when ops answer `retry`: the
/// first pull request takes the step's Jobs out of the tree, so that Argo CD
/// deletes the one that failed, and the second brings it back as it was, so
/// that Argo CD creates it and it runs anew. Each failure has a decision of
/// its own, the gate judges both pull requests as the step, and no other Job
/// runs again.
#[tokio::test]
async fn a_failed_job_runs_again_when_ops_answer_retry() {
    const NETWORK: &str = "platform/lab/system/agent-substrate/upgrade-network.yaml";
    let packs = Index::builtin().unwrap();
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &built_by_the_previous_release(),
        "tenir[bot]",
        identity(),
        gate(packs.clone()),
    )
    .unwrap();
    let cluster = RunsJobs::new(host.repository());
    let checks = NetworkFails {
        cluster: cluster.clone(),
        fails: 2,
    };
    let keeper = keeper_with(
        host,
        packs.clone(),
        &"e".repeat(64),
        checks,
        cluster.clone(),
    );
    let lab = Name::new("lab").unwrap();
    let mut opened = Vec::new();
    let mut waited = Vec::new();
    let mut answered = Vec::new();
    let mut first: Option<Vec<u8>> = None;
    let mut held = 0;
    for _ in 0..200 {
        let status = keeper.tick().await;
        match &status {
            Status::Opened { title, .. } => opened.push(title.clone()),
            Status::Idle { .. } => break,
            Status::Failed { error, .. } => panic!("after {opened:#?}: {error}"),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                assert!(
                    format!("{gate:?}").contains("approval from ops"),
                    "{title}: {gate:?}"
                );
                let found = keeper.host.all_open_changes().await.unwrap();
                let found = found
                    .iter()
                    .find(|c| c.change.number == *change)
                    .expect("the change waiting");
                keeper.host.approve(&found.change, "avery").unwrap();
                waited.push(title.clone());
            }
            Status::HeldBack { component } => {
                assert_eq!(component, "agent-substrate");
                held += 1;
                let head = keeper.host.head().await.unwrap();
                let (record, errors) =
                    Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
                assert!(errors.is_empty(), "{errors:#?}");
                let decision = record
                    .decisions
                    .values()
                    .find(|d| d.is_open())
                    .expect("the decision that holds it back");
                let retry = &decision.options[0];
                assert_eq!(retry.id.as_str(), "retry");
                assert_eq!(
                    retry.summary,
                    "Run the network step again: its Job is deleted, then applied anew."
                );
                assert!(
                    retry.summary.len() <= 75,
                    "a button's label in Slack: {retry:?}"
                );
                assert!(
                    retry
                        .cost
                        .starts_with(&format!("{NETWORK_JOB} runs once more")),
                    "the decision names the Job: {retry:?}"
                );
                assert_eq!(cluster.runs(NETWORK_JOB), held, "one run for each try");
                let bytes = record.files[NETWORK].clone();
                assert_eq!(
                    first.get_or_insert_with(|| bytes.clone()),
                    &bytes,
                    "each try runs the same Job"
                );
                answered.push(answer_open(&keeper.host, &record, "network", "retry"));
            }
            _ => {}
        }
    }
    assert_eq!(held, 2, "{opened:#?}");
    let entry_id = answered[0].trim_end_matches("-network-check").to_owned();
    assert_eq!(
        answered,
        [
            format!("{entry_id}-network-check"),
            format!("{entry_id}-network-check-2")
        ],
        "each failure has a decision of its own"
    );
    let retries: Vec<&str> = opened
        .iter()
        .filter(|t| t.contains("network"))
        .map(|t| t.rsplit(": ").next().unwrap())
        .collect();
    assert_eq!(
        retries,
        [
            "the network step",
            "the network step failed its checks",
            "the network step again, its Jobs deleted first",
            "the network step, try 2",
            "the network step failed its checks",
            "the network step again, its Jobs deleted first",
            "the network step, try 3",
        ],
        "{opened:#?}"
    );
    // Ops approve a step's run again as they approved the step.
    for title in opened
        .iter()
        .filter(|t| t.contains("Jobs deleted first") || t.contains(", try "))
    {
        assert!(
            waited.contains(title),
            "{title} waited for ops: {waited:#?}"
        );
    }
    assert_eq!(cluster.runs(NETWORK_JOB), 3, "the Job ran once a try");
    for job in ["controller", "sandbox-config", "rest"] {
        let job = format!("tenir-install/agent-substrate-upgrade-{job}");
        assert_eq!(cluster.runs(&job), 1, "{job} ran once");
    }
    let head = keeper.host.head().await.unwrap();
    let (record, _) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
    assert_eq!(substrate.version, NEXT);
    assert!(substrate.change.is_none());
    let entry = record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str() == entry_id)
        .map(|(_, e)| e)
        .expect("the upgrade's entry");
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let network: Vec<Option<StepResult>> = entry
        .steps
        .iter()
        .filter(|s| s.id.as_str() == "network")
        .map(|s| s.result)
        .collect();
    assert_eq!(
        network,
        [
            Some(StepResult::Failed),
            Some(StepResult::Failed),
            Some(StepResult::Passed)
        ]
    );
    let mismatches = tenir_packs::render::check(&record, &packs, &ArgoCd);
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// The pause step's checks fail while the flag holds: the runs in flight
/// did not end in its time. Every other step passes.
#[derive(Clone, Default)]
struct PauseFails(Arc<std::sync::atomic::AtomicBool>);

impl PauseFails {
    fn failing() -> Self {
        let fails = Self::default();
        fails.set(true);
        fails
    }

    fn set(&self, fails: bool) {
        self.0.store(fails, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Checker for PauseFails {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        let fails = step.id.as_str() == "pause" && self.0.load(std::sync::atomic::Ordering::SeqCst);
        vec![CheckRecord {
            name: format!("{}-checks", step.id),
            result: if fails {
                CheckResult::Failed
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: if fails {
                "a run of growth/notes did not end within the step's time".into()
            } else {
                "ready".into()
            },
        }]
    }
}

type Pausing = Keeper<LocalHost, GitDir, Applies, PauseFails>;

/// A keeper of this release, with its gate, on `files`, whose pause step
/// fails while `fails` says so.
fn pausing_keeper(dir: &TempDir, files: Files, fails: &PauseFails) -> Pausing {
    let packs = Index::builtin().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        identity(),
        gate(packs.clone()),
    )
    .unwrap();
    // Every image the workload's proof runs is a wrapped one.
    keeper_with(host, packs, "wrap-", fails.clone(), Applies::default())
}

/// The record on `keeper`'s main.
async fn head_of<C>(keeper: &Keeper<LocalHost, GitDir, Applies, C>) -> Snapshot {
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// Ticks, ops approving what waits for them, until `until` says so of a
/// status. The titles opened, and the last status.
async fn ticks_until(keeper: &Pausing, until: impl Fn(&Status) -> bool) -> (Vec<String>, Status) {
    let mut opened = Vec::new();
    for _ in 0..80 {
        let status = keeper.tick().await;
        match &status {
            Status::Opened { title, .. } => opened.push(title.clone()),
            Status::Failed { error, .. } => panic!("after {opened:#?}: {error}"),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                assert!(
                    format!("{gate:?}").contains("approval from ops"),
                    "{title}: {gate:?}"
                );
                let open = keeper.host.all_open_changes().await.unwrap();
                let found = open
                    .iter()
                    .find(|c| c.change.number == *change)
                    .expect("the change waiting");
                keeper.host.approve(&found.change, "avery").unwrap();
            }
            _ => {}
        }
        if until(&status) {
            return (opened, status);
        }
    }
    panic!("not yet: {opened:#?}");
}

/// The upgrade's changelog entry of `component`.
fn upgrade_entry<'r>(
    record: &'r Snapshot,
    component: &str,
) -> (
    &'r tenir_record::Id,
    &'r tenir_record::changelog::ChangelogEntry,
) {
    record
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().starts_with(&format!("upgrade-{component}-")))
        .map(|((_, id), entry)| (id, entry))
        .expect("the upgrade's entry")
}

/// After a failed pause: the upgrade's entry stays open, its last pause
/// failed, and its marker stays at the pause, which the undo lifted. One
/// decision asks ops, with `retry` and `leave` and no other answer. Gives
/// that decision.
fn failed_pause_stays_open(record: &Snapshot, component: &str) -> tenir_record::decision::Decision {
    let lab = Name::new("lab").unwrap();
    let (_, entry) = upgrade_entry(record, component);
    assert_eq!(entry.outcome, None, "the entry stays open");
    let pause = entry
        .steps
        .iter()
        .rev()
        .find(|s| s.id.as_str() == "pause")
        .expect("the pause step");
    assert_eq!(pause.result, Some(StepResult::Failed));
    let change = record.platforms[&lab]
        .component(component)
        .unwrap()
        .change
        .clone()
        .expect("the upgrade stays under way");
    assert_eq!(change.step.as_str(), "pause");
    assert!(!change.paused, "the undo lifts the pause");
    assert!(!record.platforms[&lab].paused(), "the schedules go on");
    assert!(
        cronjob(record).contains("suspend: false"),
        "the schedule runs again"
    );
    let open: Vec<_> = record
        .decisions
        .values()
        .filter(|d| d.is_open() && d.cause.starts_with(&format!("check/{component}/")))
        .collect();
    assert_eq!(open.len(), 1, "{open:#?}");
    let decision = open[0].clone();
    assert!(decision.cause.ends_with("/pause"), "{}", decision.cause);
    let ids: Vec<&str> = decision.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, ["retry", "leave"], "no answer that leads nowhere");
    assert!(
        decision.question.contains(&format!(
            "This pull request lifts that pause, so the schedules go on while ops decide, and {component}'s upgrade stays at its pause step."
        )),
        "{}",
        decision.question
    );
    decision
}

/// Agent Substrate's pause fails for a reason of its own: a run that did
/// not end within the step's time. Its undo lifts the pause, and the
/// upgrade stays open at its pause step while ops decide. `retry` pauses
/// again, in a pull request the gate passes, and the upgrade goes on from
/// there; the schedules resume at its end.
#[tokio::test]
async fn after_agent_substrate_s_pause_failed_retry_pauses_again_and_the_upgrade_goes_on() {
    let lab = Name::new("lab").unwrap();
    let dir = TempDir::new().unwrap();
    let fails = PauseFails::failing();
    let keeper = pausing_keeper(&dir, built_by_the_previous_release(), &fails);
    let (opened, _) = ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    assert!(
        opened
            .iter()
            .any(|t| t.ends_with("the pause step failed its checks")),
        "{opened:#?}"
    );
    let record = head_of(&keeper).await;
    let decision = failed_pause_stays_open(&record, "agent-substrate");
    let (retry, leave) = (&decision.options[0], &decision.options[1]);
    assert_eq!(
        retry.summary,
        "Pause the schedules and wait for the runs again."
    );
    for words in [
        "What the certificates and node-agent steps moved stays at v1.0.1, as their Jobs left it, and every other part of agent-substrate stays at v1.0.0",
        "no answer takes them back. The platform's check reads agent-substrate as it is.",
        "Tenir does not plan the move to v1.0.1 again",
    ] {
        assert!(leave.cost.contains(words), "{words:?} in {}", leave.cost);
    }
    for _ in 0..3 {
        match keeper.tick().await {
            Status::HeldBack { component } => assert_eq!(component, "agent-substrate"),
            other => panic!("nothing moves while ops decide: {other:?}"),
        }
    }
    answer_open(&keeper.host, &record, "pause", "retry");
    fails.set(false);
    // The try changes no step of the marker, so the gate judges it as
    // Tenir's note: ops' answer asked for it, and it merges alone.
    match keeper.tick().await {
        Status::Opened { title, .. } => {
            assert_eq!(title, "Move agent-substrate v1.0.1: the pause step, try 2");
        }
        other => panic!("{other:?}"),
    }
    match keeper.tick().await {
        Status::Merged { .. } => {}
        other => panic!("{other:?}"),
    }
    let (opened, _) = ticks_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the worker-pools step")),
    )
    .await;
    assert_eq!(
        opened,
        ["Move agent-substrate v1.0.1: the worker-pools step"]
    );
    assert!(
        head_of(&keeper).await.platforms[&lab].paused(),
        "the try pauses the schedules again"
    );
    ticks_until(&keeper, |s| matches!(s, Status::Idle { .. })).await;
    let record = head_of(&keeper).await;
    let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
    assert_eq!(substrate.version, NEXT);
    assert!(substrate.change.is_none());
    assert!(!record.platforms[&lab].paused(), "they resume at its end");
    let (_, entry) = upgrade_entry(&record, "agent-substrate");
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let pauses: Vec<Option<StepResult>> = entry
        .steps
        .iter()
        .filter(|s| s.id.as_str() == "pause")
        .map(|s| s.result)
        .collect();
    assert_eq!(pauses, [Some(StepResult::Failed), Some(StepResult::Passed)]);
}

/// `leave` after Agent Substrate's failed pause ends the upgrade there, as
/// `leave` ends a paused settings change: the cluster's tree goes back to
/// the commit where the upgrade began, the marker goes, the schedules run,
/// and the entry ends failed, since the steps before the pause undo by
/// restoring. The keeper does not try the move again.
#[tokio::test]
async fn after_agent_substrate_s_pause_failed_leave_ends_the_upgrade_there() {
    let lab = Name::new("lab").unwrap();
    let dir = TempDir::new().unwrap();
    let fails = PauseFails::failing();
    let files = built_by_the_previous_release();
    let keeper = pausing_keeper(&dir, files.clone(), &fails);
    ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let record = head_of(&keeper).await;
    failed_pause_stays_open(&record, "agent-substrate");
    answer_open(&keeper.host, &record, "pause", "leave");
    let (opened, _) = ticks_until(&keeper, |s| matches!(s, Status::Idle { .. })).await;
    assert_eq!(
        opened,
        ["Move agent-substrate v1.0.1: left at the pause step"]
    );
    let record = head_of(&keeper).await;
    let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
    assert_eq!(substrate.version, AT, "it stays at its version");
    assert!(substrate.change.is_none(), "the marker goes");
    assert!(!record.platforms[&lab].paused());
    for (path, bytes) in &files {
        if path.starts_with("platform/lab/") {
            assert_eq!(
                record.files.get(path),
                bytes.as_ref(),
                "{path} is back as it was committed"
            );
        }
    }
    let (_, entry) = upgrade_entry(&record, "agent-substrate");
    assert_eq!(entry.outcome, Some(Outcome::Failed));
    assert!(
        !record.decisions.values().any(|d| d.is_open()),
        "no decision is open"
    );
    let decisions = record.decisions.len();
    for _ in 0..4 {
        match keeper.tick().await {
            Status::Idle { .. } => {}
            other => panic!("the keeper stops: {other:?}"),
        }
    }
    assert!(keeper.host.all_open_changes().await.unwrap().is_empty());
    assert_eq!(head_of(&keeper).await.decisions.len(), decisions);
}

/// Ops take a decision back by removing its file in a pull request, as a
/// person does: the gate judges it, and it merges only if the gate lets it.
async fn take_back(keeper: &Pausing, id: &str, by: &str) {
    let change = keeper
        .host
        .open_change_as(
            NewChange {
                branch: format!("{by}/take-back-{id}"),
                title: format!("Take back {id}"),
                body: String::new(),
                files: BTreeMap::from([(format!("decisions/{id}.yaml"), None)]),
            },
            by,
        )
        .unwrap();
    keeper.host.merge(&change).await.unwrap();
}

/// Ops take `leave` back by removing the decision's file. The keeper acts as
/// if the question had never been answered: it plans the upgrade again, the
/// pause fails again and it asks again, and ops' `retry` lets the upgrade go
/// on. The gate judges ops' removal.
#[tokio::test]
async fn a_leave_taken_back_asks_again_and_the_upgrade_goes_on() {
    let lab = Name::new("lab").unwrap();
    let dir = TempDir::new().unwrap();
    let fails = PauseFails::failing();
    let keeper = pausing_keeper(&dir, built_by_the_previous_release(), &fails);
    ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let record = head_of(&keeper).await;
    failed_pause_stays_open(&record, "agent-substrate");
    let left = answer_open(&keeper.host, &record, "pause", "leave");
    ticks_until(&keeper, |s| matches!(s, Status::Idle { .. })).await;
    for _ in 0..3 {
        assert!(matches!(keeper.tick().await, Status::Idle { .. }));
    }
    take_back(&keeper, &left, "avery").await;
    assert!(
        !head_of(&keeper)
            .await
            .decisions
            .contains_key(&tenir_record::Id::new(left.as_str()).unwrap())
    );
    ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let record = head_of(&keeper).await;
    let open: Vec<_> = record.decisions.values().filter(|d| d.is_open()).collect();
    assert_eq!(
        open.len(),
        1,
        "the keeper asks again: {:#?}",
        record.decisions
    );
    answer_open(&keeper.host, &record, "pause", "retry");
    fails.set(false);
    ticks_until(&keeper, |s| matches!(s, Status::Idle { .. })).await;
    let record = head_of(&keeper).await;
    let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
    assert_eq!(substrate.version, NEXT, "the upgrade went on");
}

/// AX's pause is its upgrade's first step, so its revert takes back all
/// the upgrade did: `leave` there is the undo of the whole change, and the
/// decision says so and offers no other. The tree goes back as it was
/// committed, AX stays at its version with its schedule running, and the
/// entry ends undone. The keeper does not try the move again.
#[tokio::test]
async fn after_ax_s_pause_failed_leave_takes_the_whole_upgrade_back() {
    let lab = Name::new("lab").unwrap();
    let dir = TempDir::new().unwrap();
    let fails = PauseFails::failing();
    let keeper = pausing_keeper(&dir, base(), &fails);
    ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let record = head_of(&keeper).await;
    let decision = failed_pause_stays_open(&record, "ax");
    let leave = &decision.options[1];
    assert_eq!(leave.summary, "End ax's upgrade here.");
    for words in [
        "the upgrade is taken back whole",
        "Nothing of the upgrade has changed the cluster yet, so nothing of it stays: ax stays at 0123456789ab, as it was before the upgrade.",
    ] {
        assert!(leave.cost.contains(words), "{words:?} in {}", leave.cost);
    }
    answer_open(&keeper.host, &record, "pause", "leave");
    let (opened, _) = ticks_until(&keeper, |s| matches!(s, Status::Idle { .. })).await;
    assert_eq!(opened.len(), 1, "{opened:#?}");
    assert!(opened[0].ends_with("left at the pause step"), "{opened:#?}");
    // Nothing else was merged under the cluster's tree since the upgrade
    // began, so the pull request names nothing else it takes back.
    let said = opened_body(&dir, "left at the pause step");
    assert!(!said.contains("It also takes back"), "{said}");
    let record = head_of(&keeper).await;
    let ax = record.platforms[&lab].component("ax").unwrap();
    assert_eq!(ax.version, OLD_AX);
    assert!(ax.change.is_none());
    assert!(cronjob(&record).contains("suspend: false"));
    for (path, bytes) in base() {
        if path.starts_with("platform/lab/") {
            assert_eq!(
                record.files.get(&path),
                bytes.as_ref(),
                "{path} is back as it was committed"
            );
        }
    }
    let (_, entry) = upgrade_entry(&record, "ax");
    assert_eq!(entry.outcome, Some(Outcome::Undone));
    for _ in 0..4 {
        match keeper.tick().await {
            Status::Idle { .. } => {}
            other => panic!("the keeper stops: {other:?}"),
        }
    }
    assert!(keeper.host.all_open_changes().await.unwrap().is_empty());
}

/// A person pushes `files` to main, as a merge of their own does.
fn person_pushes(host: &LocalHost, files: BTreeMap<String, Option<Vec<u8>>>) {
    let clone = TempDir::new().unwrap();
    let work = tenir_githost::repo::Workdir::clone(
        host.repository().to_str().unwrap(),
        &clone.path().join("work"),
        Identity {
            name: "avery".into(),
            email: "avery@example.test".into(),
        },
    )
    .unwrap();
    work.checkout("main").unwrap();
    work.commit(&files, "a person's change").unwrap();
    work.push("main").unwrap();
}

/// The body of the pull request the keeper opened last with `title`'s end.
fn opened_body(dir: &TempDir, ends: &str) -> String {
    let mut found = None;
    for entry in std::fs::read_dir(dir.path().join("pulls")).unwrap() {
        let pull: serde_json::Value =
            serde_json::from_slice(&std::fs::read(entry.unwrap().path()).unwrap()).unwrap();
        let number = pull["number"].as_u64().unwrap_or(0);
        if pull["title"].as_str().is_some_and(|t| t.ends_with(ends))
            && found.as_ref().is_none_or(|(n, _)| number > *n)
        {
            found = Some((number, pull["body"].as_str().unwrap().to_owned()));
        }
    }
    found.expect("the pull request").1
}

/// A pause tried again that fails again has a decision of its own, and
/// `leave` to that one ends the upgrade there, with both tries of the pause
/// failed in the entry.
#[tokio::test]
async fn after_agent_substrate_s_pause_failed_twice_leave_ends_the_upgrade_there() {
    let lab = Name::new("lab").unwrap();
    let dir = TempDir::new().unwrap();
    let fails = PauseFails::failing();
    let keeper = pausing_keeper(&dir, built_by_the_previous_release(), &fails);
    ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let record = head_of(&keeper).await;
    let first = answer_open(&keeper.host, &record, "pause", "retry");
    let (opened, _) = ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    assert_eq!(
        opened,
        [
            "Move agent-substrate v1.0.1: the pause step, try 2",
            "Move agent-substrate v1.0.1: the pause step failed its checks"
        ]
    );
    let record = head_of(&keeper).await;
    failed_pause_stays_open(&record, "agent-substrate");
    let second = answer_open(&keeper.host, &record, "pause", "leave");
    assert_eq!(second, format!("{first}-2"), "a decision for each try");
    let (opened, _) = ticks_until(&keeper, |s| matches!(s, Status::Idle { .. })).await;
    assert_eq!(
        opened,
        ["Move agent-substrate v1.0.1: left at the pause step"]
    );
    let record = head_of(&keeper).await;
    let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
    assert_eq!(substrate.version, AT);
    assert!(substrate.change.is_none());
    assert!(!record.platforms[&lab].paused());
    let (_, entry) = upgrade_entry(&record, "agent-substrate");
    assert_eq!(entry.outcome, Some(Outcome::Failed));
    let pauses: Vec<Option<StepResult>> = entry
        .steps
        .iter()
        .filter(|s| s.id.as_str() == "pause")
        .map(|s| s.result)
        .collect();
    assert_eq!(pauses, [Some(StepResult::Failed), Some(StepResult::Failed)]);
    for _ in 0..3 {
        match keeper.tick().await {
            Status::Idle { .. } => {}
            other => panic!("the keeper stops: {other:?}"),
        }
    }
}

/// AX's pause that failed and is tried again: the try pauses the
/// schedules again, and AX's upgrade goes on from there to its end.
#[tokio::test]
async fn after_ax_s_pause_failed_retry_pauses_again_and_ax_moves() {
    let lab = Name::new("lab").unwrap();
    let dir = TempDir::new().unwrap();
    let fails = PauseFails::failing();
    let keeper = pausing_keeper(&dir, base(), &fails);
    ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let record = head_of(&keeper).await;
    failed_pause_stays_open(&record, "ax");
    answer_open(&keeper.host, &record, "pause", "retry");
    fails.set(false);
    let (opened, _) = ticks_until(
        &keeper,
        |s| matches!(s, Status::Opened { title, .. } if title.ends_with("the backup-database step")),
    )
    .await;
    assert!(opened[0].ends_with("the pause step, try 2"), "{opened:#?}");
    assert!(head_of(&keeper).await.platforms[&lab].paused());
    ticks_until(&keeper, |s| matches!(s, Status::Idle { .. })).await;
    let record = head_of(&keeper).await;
    let ax = record.platforms[&lab].component("ax").unwrap();
    assert_eq!(ax.version, NEW_AX);
    assert!(ax.change.is_none());
    assert!(cronjob(&record).contains("suspend: false"));
    let (_, entry) = upgrade_entry(&record, "ax");
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let pauses: Vec<Option<StepResult>> = entry
        .steps
        .iter()
        .filter(|s| s.id.as_str() == "pause")
        .map(|s| s.result)
        .collect();
    assert_eq!(pauses, [Some(StepResult::Failed), Some(StepResult::Passed)]);
}

/// `leave` brings the platform's folder back whole to where the upgrade
/// began, so a person's merge under it while ops decided goes back with
/// it: the pull request names that file.
#[tokio::test]
async fn a_leave_names_what_a_person_merged_under_the_platform_while_ops_decided() {
    const OTHER: &str = "platform/lab/system/ax/server.yaml";
    let dir = TempDir::new().unwrap();
    let fails = PauseFails::failing();
    let files = built_by_the_previous_release();
    let keeper = pausing_keeper(&dir, files.clone(), &fails);
    ticks_until(&keeper, |s| matches!(s, Status::HeldBack { .. })).await;
    let before = files[OTHER].clone().unwrap();
    person_pushes(
        &keeper.host,
        BTreeMap::from([(
            OTHER.to_owned(),
            Some([before.clone(), b"# a person's note\n".to_vec()].concat()),
        )]),
    );
    let record = head_of(&keeper).await;
    answer_open(&keeper.host, &record, "pause", "leave");
    ticks_until(&keeper, |s| matches!(s, Status::Idle { .. })).await;
    let said = opened_body(&dir, "left at the pause step");
    assert!(
        said.contains(&format!(
            "It also takes back what changed under `platform/lab/` since then and is not this upgrade's own: `{OTHER}`."
        )),
        "{said}"
    );
    assert!(
        !said.contains("upgrade-certificates.yaml"),
        "the upgrade's own files are not named: {said}"
    );
    let record = head_of(&keeper).await;
    assert_eq!(record.files[OTHER], before, "taken back with it");
}
