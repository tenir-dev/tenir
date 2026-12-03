// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! AX's upgrade with fake adapters: the keeper pauses the schedules and
//! waits for the running run, wraps the workload's image with the new
//! runner, proves it, switches to it and finishes; or, when the proof
//! fails, reverts the whole upgrade and opens one decision for ops.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost};
use tenir_keeper::checks::scenario::{ScenarioOutcome, ScenarioPlan, ScenarioRun, Scenarios};
use tenir_keeper::execute::Checker;
use tenir_keeper::run::RunResult;
use tenir_keeper::runs::{RunSummary, RunsError};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::render::{ArgoCd, render};
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome};
use tenir_record::platform::Component;
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

const OLD_AX: &str = "0123456789ab";
/// The commit this release's AX pack pins, as the built tree has it.
const NEW_AX: &str = "28c414720e32";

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

struct Passes;

impl Checker for Passes {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: format!("{}-moved", step.id),
            result: CheckResult::Passed,
            at: now(),
            evidence: "ready".into(),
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
    let (record, errors) = Snapshot::from_files(files.clone());
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = render(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &ArgoCd,
    )
    .unwrap();
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), bytes);
    }
    let text = String::from_utf8(files["platform/lab/platform.yaml"].clone()).unwrap();
    let entry = text
        .find(&format!("  - name: {component}\n"))
        .expect("the component's entry");
    let version = format!("    version: {at}\n");
    let line = entry + text[entry..].find(&version).expect("its version");
    let platform = format!(
        "{}    version: {old}\n{}",
        &text[..line],
        &text[line + version.len()..]
    );
    files.insert("platform/lab/platform.yaml".into(), platform.into_bytes());
    files.into_iter().map(|(k, v)| (k, Some(v))).collect()
}

/// The gate as `tenir verify` runs it: a revert is judged by being the
/// revision where the change began.
fn gate() -> Box<GateFn> {
    Box::new(|input| {
        let packs = Index::builtin().unwrap();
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

fn keeper_on(dir: &TempDir, passing: &str, files: Files) -> Upgrading {
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    let host = LocalHost::create(dir.path(), &files, "tenir[bot]", identity, gate()).unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );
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
    };
    keeper
        .with(Applies, Passes, inputs)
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

#[tokio::test]
async fn a_failed_proof_reverts_the_whole_ax_upgrade_and_asks_ops_once() {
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
    // The install's Job and its settings as the older release rendered them.
    const INSTALL: &str = "platform/lab/system/agent-substrate/install.yaml";
    let mut files = aged("agent-substrate", "v1.0.0", "v0.9.0");
    let newer = files[INSTALL].clone().unwrap();
    let older = String::from_utf8(newer.clone())
        .unwrap()
        .replace("v1.0.0", "v0.9.0")
        .into_bytes();
    assert_ne!(older, newer);
    files.insert(INSTALL.into(), Some(older.clone()));
    let dir = TempDir::new().unwrap();
    let keeper = keeper_on(&dir, &"e".repeat(64), files);
    let lab = Name::new("lab").unwrap();
    let mut opened = Vec::new();
    for _ in 0..80 {
        let record = head(&keeper).await;
        let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
        let moved = match &substrate.change {
            Some(change) => change.step.as_str() == "installer",
            None => substrate.version == "v1.0.0",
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
    let record = head(&keeper).await;
    let substrate = record.platforms[&lab].component("agent-substrate").unwrap();
    assert_eq!(substrate.version, "v1.0.0");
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
    let mismatches = tenir_packs::render::check(&record, &Index::builtin().unwrap(), &ArgoCd);
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// What the planner plans for `component` on the record `files`.
fn planned(files: Files, component: &str) -> tenir_keeper::plan::Planned {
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
    };
    tenir_keeper::plan::plan(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &inputs,
    )
    .components
    .into_iter()
    .find(|p| p.component.name.as_str() == component)
    .unwrap_or_else(|| panic!("no change of {component} is planned"))
}

/// A failed step of AX's upgrade takes the cluster's whole tree back to the
/// commit the upgrade began from, since every step undoes by a revert; so the
/// keeper never puts the end of the change before it into its first pull
/// request. Agent Substrate's upgrade, whose steps mostly restore, and an
/// install go back a step at a time, and do take that end.
#[test]
fn only_an_upgrade_that_a_revert_undoes_throughout_goes_back_whole() {
    use tenir_keeper::execute::goes_back_whole;
    let ax = planned(base(), "ax");
    assert_eq!(ax.phase, tenir_record::platform::Phase::Upgrade);
    assert!(goes_back_whole(&ax), "{:?}", ax.steps);
    let substrate = planned(
        aged("agent-substrate", "v1.0.0", "v0.9.0"),
        "agent-substrate",
    );
    assert_eq!(substrate.phase, tenir_record::platform::Phase::Upgrade);
    assert!(!goes_back_whole(&substrate), "{:?}", substrate.steps);
    let mut install = ax;
    install.phase = tenir_record::platform::Phase::Install;
    assert!(!goes_back_whole(&install));
}
