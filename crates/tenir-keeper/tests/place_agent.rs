// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper places an accepted agent: one change for each agent, with its
//! file and its team's session driver, and no image wrapped.
//! It places an agent only on a platform that can serve it, an agent that
//! cannot be rendered costs itself alone, a new version of a placed agent is
//! placed beside the version that serves, tried, then given to new
//! sessions, and a placed agent is not taken off until retiring is built.
//! Nothing here
//! runs on a cluster.
//!
//! The record of `fixtures/records/trees/agents-placed` is a platform the
//! planner and the renderer build: the first test here builds it, and with
//! `TENIR_UPDATE_FIXTURES=1` writes it.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use tempfile::TempDir;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost};
use tenir_keeper::branch::Closed;
use tenir_keeper::declare::Declaration;
use tenir_keeper::materialise::{
    REMOVAL_WAITS, agent_change, agent_placed_as_accepted, agent_waits, materialise, pending,
};
use tenir_keeper::plan::{Inputs, plan};
use tenir_keeper::trial::{Progress, Trials, Wrap};
use tenir_keeper::{GitDir, Keeper, Status};
use tenir_packs::Index;
use tenir_record::changelog::{ChangelogEntry, Outcome};
use tenir_record::platform::PlacedAgent;
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::{Id, Name, Snapshot};

/// The keeper's image in the fixture: the `tenir` component's, which the
/// door's key relay and every session driver run.
const KEEPER_IMAGE: &str = "ghcr.io/tenir-dev/tenir:0.9.0";
/// When the fixture's agent was placed.
const PLACED_AT: &str = "2026-12-10T09:00:00Z";

/// A trial runner that must never be asked to wrap an agent's image, which
/// is run as it is. It wraps a task's at once, as the cluster's Job does.
struct NoAgentWraps;

impl Trials for NoAgentWraps {
    fn wrap<'a>(
        &'a self,
        key: &'a str,
        image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Wrap> + Send + 'a>> {
        assert!(
            !image.starts_with("ghcr.io/acme/agents/"),
            "{key}: an agent's image is not wrapped"
        );
        Box::pin(async move {
            Wrap::Wrapped(Box::new(tenir_oci::Wrapped {
                original: image.into(),
                layer: format!("sha256:{}", "1".repeat(64)),
                wrapped: format!(
                    "ghcr.io/acme/agents/triage:wrap-2-2@sha256:{}",
                    "e".repeat(64)
                ),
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
        _declaration: &'a Declaration,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Progress> + Send + 'a>> {
        Box::pin(async { Progress::Running })
    }

    fn clean<'a>(
        &'a self,
        _declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

fn lab() -> Name {
    Name::new("lab").unwrap()
}

fn packs() -> Index {
    Index::builtin().unwrap()
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/agents-placed")
}

fn workload(name: &str) -> WorkloadRef {
    WorkloadRef::parse(name).unwrap()
}

/// The fixture's record, as committed.
fn fixture() -> Snapshot {
    let (record, errors) = Snapshot::from_dir(&root()).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// What the keeper sets up the planner with in the fixture: as a keeper's
/// own, with Tenir itself in the record.
fn inputs() -> Inputs {
    Inputs {
        keeper_image: KEEPER_IMAGE.into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: None,
        gitops_present: true,
        today: None,
        also: vec!["tenir".into()],
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    }
}

/// The files that make `record` the platform the planner builds for it, with
/// `placed` placed as their files are accepted, against `record`: its
/// platform file and its generated tree, as the keeper writes them.
fn build(record: &Snapshot, placed: &[&str]) -> Files {
    let packs = packs();
    let mut planned = record.clone();
    let platform = planned.platforms.get_mut(&lab()).unwrap();
    platform.components.clear();
    platform.agents.clear();
    platform.workloads.clear();
    let mut platform = platform.clone();
    for p in plan(&planned, &lab(), &packs, &inputs()).components {
        platform.components.push(p.component);
    }
    for name in placed {
        let w = workload(name);
        let accepted = &record.workloads[&w].workload;
        platform.agents.push(
            PlacedAgent::of(&w, accepted, Some(Timestamp::parse(PLACED_AT).unwrap())).unwrap(),
        );
    }
    tenir_keeper::execute::platform_files(record, &lab(), &packs, &platform).unwrap()
}

/// `record` with `files` laid over it.
fn with(record: &Snapshot, files: &Files) -> Snapshot {
    let mut all = record.files.clone();
    for (path, bytes) in files {
        match bytes {
            Some(bytes) => {
                all.insert(path.clone(), bytes.clone());
            }
            None => {
                all.remove(path);
            }
        }
    }
    let (record, errors) = Snapshot::from_files(all);
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// The fixture built with `placed` placed.
fn placed(placed: &[&str]) -> Snapshot {
    let record = fixture();
    let files = build(&record, placed);
    with(&record, &files)
}

fn host(dir: &TempDir, record: &Snapshot) -> LocalHost {
    host_gated(dir, record, Gate::Passed)
}

/// The same, each change's gate as `gate`.
fn host_gated(dir: &TempDir, record: &Snapshot, gate: Gate) -> LocalHost {
    let files: Files = record
        .files
        .iter()
        .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
        .collect();
    LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(move |_| gate.clone()),
    )
    .unwrap()
}

/// The next placing, with the plan's pending changes as the keeper works
/// them out, and what it said of each agent.
async fn next_said(
    host: &LocalHost,
    record: &Snapshot,
) -> (Option<Status>, BTreeMap<WorkloadRef, String>) {
    let packs = packs();
    let planned = plan(record, &lab(), &packs, &inputs());
    let pending = pending(record, &lab(), &planned);
    let mut said = BTreeMap::new();
    let status = materialise(
        host,
        &NoAgentWraps,
        record,
        &lab(),
        &record.platforms[&lab()],
        &packs,
        "tenir/",
        &Closed::default(),
        &pending,
        &mut said,
    )
    .await
    .unwrap();
    (status, said)
}

async fn next(host: &LocalHost, record: &Snapshot) -> Option<Status> {
    next_said(host, record).await.0
}

fn opened(status: Option<Status>) -> (u64, String) {
    match status {
        Some(Status::Opened { change, title }) => (change, title),
        other => panic!("a change was to be opened: {other:?}"),
    }
}

/// The paths of the open change `number` touches.
async fn paths(host: &LocalHost, number: u64) -> Vec<String> {
    host.all_open_changes()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.change.number == number)
        .unwrap_or_else(|| panic!("change {number} is open"))
        .paths
}

/// How many pull requests the host has ever had, open or closed.
fn pulls(dir: &TempDir) -> usize {
    std::fs::read_dir(dir.path().join("pulls")).unwrap().count()
}

#[test]
fn the_agents_placed_fixture_is_the_platform_the_planner_and_the_renderer_build() {
    let record = fixture();
    let files = build(&record, &["growth/release-helper"]);
    if std::env::var_os("TENIR_UPDATE_FIXTURES").is_some() {
        for (path, bytes) in &files {
            let at = root().join(path);
            match bytes {
                Some(bytes) => {
                    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                    std::fs::write(&at, bytes).unwrap();
                }
                None => std::fs::remove_file(&at).unwrap(),
            }
        }
        return;
    }
    assert!(
        files.is_empty(),
        "the fixture is not what the planner and the renderer build; run this test with TENIR_UPDATE_FIXTURES=1: {:?}",
        files.keys().collect::<Vec<_>>()
    );
    let platform = &record.platforms[&lab()];
    let packs_of: Vec<&str> = platform
        .components
        .iter()
        .map(|c| c.pack.as_str())
        .collect();
    for pack in ["agent-substrate", "worker-pool", "door", "tenir"] {
        assert!(packs_of.contains(&pack), "{pack}: {packs_of:?}");
    }
    let substrate = platform.component("agent-substrate").unwrap();
    assert_eq!(
        substrate.parameters.get("agentTeams"),
        Some(&tenir_record::platform::Parameter::Text(
            "claims,growth".into()
        ))
    );
    assert_eq!(
        platform
            .agents
            .iter()
            .map(|a| a.workload.to_string())
            .collect::<Vec<_>>(),
        ["growth/release-helper"]
    );
    // The planner has nothing more to do on it.
    assert!(
        plan(&record, &lab(), &packs(), &inputs()).is_empty(),
        "{:#?}",
        plan(&record, &lab(), &packs(), &inputs())
    );
}

#[tokio::test]
async fn each_accepted_agent_is_placed_by_a_change_of_its_own_and_nothing_is_wrapped() {
    let dir = TempDir::new().unwrap();
    let record = placed(&[]);
    let host = host(&dir, &record);
    let mut titles = Vec::new();
    for _ in 0..3 {
        // The change under way is not opened twice: the next agent is.
        titles.push(opened(next(&host, &record).await));
    }
    assert_eq!(
        titles.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(),
        [
            "Place claims/intake on lab",
            "Place growth/notes on lab",
            "Place growth/release-helper on lab"
        ]
    );
    assert!(
        next(&host, &record).await.is_none(),
        "every agent has its change"
    );

    // The change of the last carries the platform file's entry, the agent's
    // file, the door's route, and the team's session driver with its first
    // agent.
    assert_eq!(
        paths(&host, titles[2].0).await,
        [
            "platform/lab/apps/growth/release-helper.yaml",
            "platform/lab/platform.yaml",
            "platform/lab/system/door/config.yaml",
            "platform/lab/system/door/network-policy.yaml",
            "platform/lab/system/tenir-credentials/policy.yaml",
            "platform/lab/system/tenir-credentials/restart.yaml",
            "platform/lab/system/tenir-runs-growth/keeper-trial.yaml",
            "platform/lab/system/tenir-runs-growth/namespace.yaml",
            "platform/lab/system/tenir-runs-growth/scenario.yaml",
            "platform/lab/system/tenir-runs-growth/session-driver-workers.yaml",
            "platform/lab/system/tenir-runs-growth/session-driver.yaml",
        ]
        .map(String::from)
    );
    // The branch is named by the agent and the first twelve digits of its image.
    assert!(
        host.has_branch("tenir/place/growth/release-helper-4be1a3c5d7e9")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn an_agent_that_is_placed_as_accepted_is_left_alone() {
    let dir = TempDir::new().unwrap();
    let record = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let host = host(&dir, &record);
    let (status, said) = next_said(&host, &record).await;
    assert!(status.is_none(), "{status:?}");
    assert!(said.is_empty(), "{said:?}");
    let platform = &record.platforms[&lab()];
    for placed in &platform.agents {
        let dir = &record.workloads[&placed.workload];
        assert!(agent_placed_as_accepted(placed, &dir.workload));
    }
}

/// The fixture, with `growth/release-helper`'s file as `edit` makes it.
fn edited(record: &Snapshot, edit: impl Fn(&str) -> String) -> Snapshot {
    let path = "workloads/growth/release-helper/workload.yaml";
    let text = String::from_utf8(record.files[path].clone()).unwrap();
    let changed = edit(&text);
    assert_ne!(changed, text, "the edit changes the file");
    let files = Files::from([(path.to_owned(), Some(changed.into_bytes()))]);
    with(record, &files)
}

/// A change that holds a new version and a change that alone would be none
/// is placed beside the version that serves whole, as its next version:
/// no half of an accepted file is placed, and the version that serves
/// stays as it was placed.
#[tokio::test]
async fn a_mixed_change_of_a_placed_agent_is_placed_beside_it_whole() {
    let record = edited(&fixture(), |t| {
        t.replace(
            "callers: [\"pod:helpdesk/web\"]",
            "callers: [\"pod:helpdesk/web\", claims/intake]",
        )
        .replace(
            "@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9",
            "@sha256:5be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9",
        )
    });
    let helper = workload("growth/release-helper");
    let words = agent_change(
        &record.platforms[&lab()]
            .agents
            .iter()
            .find(|a| a.workload == helper)
            .unwrap()
            .clone(),
        &record.workloads[&helper].workload,
    );
    assert_eq!(
        words,
        format!(
            "its change of image is a new version, and its change of serve, which alone would be none, comes with it, since no half of an accepted file is placed: {}, with the callers, reach and atOnce placed then",
            tenir_keeper::materialise::NEW_VERSION_BESIDE
        )
    );
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    // The other two agents are placed first.
    for _ in 0..2 {
        let (_, title) = opened(next(&host, &record).await);
        assert!(!title.contains("release-helper"), "{title}");
    }
    let (number, title) = opened(next(&host, &record).await);
    assert_eq!(
        title,
        tenir_keeper::materialise::beside_title(&helper, &lab())
    );
    assert!(
        paths(&host, number)
            .await
            .contains(&"platform/lab/platform.yaml".to_owned())
    );
}

#[tokio::test]
async fn a_placed_agent_that_is_no_longer_accepted_stays_as_placed_and_says_why() {
    let built = fixture();
    let mut files = built.files.clone();
    files.retain(|path, _| !path.starts_with("workloads/growth/release-helper/"));
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let mut titles = Vec::new();
    while let Some(Status::Opened { title, .. }) = next(&host, &record).await {
        titles.push(title);
    }
    assert!(
        !titles.iter().any(|t| t.contains("release-helper")),
        "nothing takes it off: {titles:?}"
    );
    let (_, said) = next_said(&host, &record).await;
    assert_eq!(
        said.get(&workload("growth/release-helper"))
            .map(String::as_str),
        Some(REMOVAL_WAITS)
    );
    assert!(REMOVAL_WAITS.contains("its removal waits for retiring to be built"));
    let views = tenir_keeper::state::workload_views(&record, &lab(), &[], &[]);
    let view = views
        .iter()
        .find(|v| v.workload == "growth/release-helper")
        .unwrap();
    assert!(view.because.contains(REMOVAL_WAITS), "{}", view.because);
}

/// A placed agent still tried before it serves comes off when its file goes,
/// so its status does not say that its removal waits.
#[tokio::test]
async fn the_status_of_an_agent_tried_before_it_serves_whose_file_went_says_it_comes_off() {
    let built = fixture();
    let mut files = built.files.clone();
    files.retain(|path, _| !path.starts_with("workloads/growth/release-helper/"));
    let (mut record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    for platform in record.platforms.values_mut() {
        for agent in &mut platform.agents {
            agent.trying = true;
        }
    }
    let views = tenir_keeper::state::workload_views(&record, &lab(), &[], &[]);
    let view = views
        .iter()
        .find(|v| v.workload == "growth/release-helper")
        .unwrap();
    assert!(!view.because.contains("removal waits"), "{}", view.because);
    assert!(
        view.because.contains("Tenir takes it off"),
        "{}",
        view.because
    );
}

/// The fixture, with nothing placed, a task of growth's beside the agents,
/// and claims' intake reaching a model credential the charter does not
/// define: its file cannot be rendered.
fn with_a_task_and_an_agent_that_cannot_render() -> Snapshot {
    let record = fixture();
    let mut files = record.files.clone();
    let charter = String::from_utf8(files["charter/lab.yaml"].clone()).unwrap();
    files.insert(
        "charter/lab.yaml".into(),
        charter
            .replace(
                "  - { type: agent, sandbox: gvisor }",
                "  - { type: agent, sandbox: gvisor }\n  - { type: task, sandbox: gvisor }",
            )
            .into_bytes(),
    );
    files.insert(
        "workloads/growth/triage/workload.yaml".into(),
        b"kind: Workload
version: v1alpha1
type: task
team: growth
image: ghcr.io/acme/triage@sha256:3333333333333333333333333333333333333333333333333333333333333333
run: { finishWithin: 5m }
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
"
        .to_vec(),
    );
    let intake = String::from_utf8(files["workloads/claims/intake/workload.yaml"].clone()).unwrap();
    files.insert(
        "workloads/claims/intake/workload.yaml".into(),
        intake
            .replace("reach:\n  hosts: []", "reach:\n  model: claims-nowhere")
            .into_bytes(),
    );
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    let files = build(&record, &[]);
    with(&record, &files)
}

#[tokio::test]
async fn an_agent_that_cannot_be_rendered_does_not_stop_the_others() {
    let record = with_a_task_and_an_agent_that_cannot_render();
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let mut titles = Vec::new();
    let said = loop {
        let (status, said) = next_said(&host, &record).await;
        match status {
            Some(Status::Opened { title, .. }) => titles.push(title),
            _ => break said,
        }
    };
    assert_eq!(
        titles,
        [
            "Place growth/notes on lab",
            "Place growth/release-helper on lab",
            "Place growth/triage on lab"
        ]
    );
    let why = &said[&workload("claims/intake")];
    assert!(
        why.contains("cannot be rendered") && why.contains("claims-nowhere"),
        "{why}"
    );
}

#[test]
fn an_agent_waits_for_a_platform_that_can_serve_it() {
    let record = fixture();
    let platform = &record.platforms[&lab()];
    let none = BTreeMap::new();
    assert_eq!(
        agent_waits(platform, &none, &Name::new("growth").unwrap()),
        None
    );
    // A team whose atespace the settings do not give yet.
    assert!(
        agent_waits(platform, &none, &Name::new("sales").unwrap())
            .unwrap()
            .contains("give sales its atespace")
    );
    // Without the door, or with its change under way.
    let mut without = platform.clone();
    without.components.retain(|c| c.pack.as_str() != "door");
    assert_eq!(
        agent_waits(&without, &none, &Name::new("growth").unwrap()).as_deref(),
        Some("it waits for the door to be installed")
    );
}

#[tokio::test]
async fn an_agent_is_not_placed_while_ops_declined_the_door() {
    let mut record = placed(&[]);
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.components.retain(|c| c.pack.as_str() != "door");
    // Ops declined the door's install, which the plan still asks.
    let planned = plan(&record, &lab(), &packs(), &inputs());
    let door = planned
        .components
        .iter()
        .find(|p| p.component.pack.as_str() == "door")
        .expect("the plan asks for the door");
    let stem = tenir_keeper::execute::stem(door);
    // An entry of another record, made the door's declined install.
    let text =
        std::fs::read_to_string(root().join("../agents/changelog/lab/20261120t070003-build.yaml"))
            .unwrap();
    let mut entry: ChangelogEntry = serde_saphyr::from_str(&text).unwrap();
    entry.outcome = Some(Outcome::Declined);
    record
        .changelog
        .insert((lab(), Id::new(&stem).unwrap()), entry);
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let (status, said) = next_said(&host, &record).await;
    assert!(
        matches!(status, Some(Status::Materialising { .. })),
        "{status:?}"
    );
    for agent in ["claims/intake", "growth/notes", "growth/release-helper"] {
        let why = &said[&workload(agent)];
        assert!(
            why.contains("the door") && why.contains("declined"),
            "{agent}: {why}"
        );
    }
    assert_eq!(pulls(&dir), 0);
}

#[tokio::test]
async fn an_agent_is_not_placed_while_its_team_s_atespace_waits() {
    // Claims has no atespace yet: Agent Substrate's settings change, which
    // adds it, waits.
    let mut record = placed(&[]);
    let substrate = record
        .platforms
        .get_mut(&lab())
        .unwrap()
        .components
        .iter_mut()
        .find(|c| c.pack.as_str() == "agent-substrate")
        .unwrap();
    substrate.parameters.insert(
        "agentTeams".into(),
        tenir_record::platform::Parameter::Text("growth".into()),
    );
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let (_, said) = next_said(&host, &record).await;
    for agent in ["claims/intake", "growth/notes"] {
        let why = &said[&workload(agent)];
        assert!(
            why.contains("Agent Substrate") && why.contains("settings waits"),
            "{agent}: {why}"
        );
    }
}

fn keeper(host: LocalHost) -> Keeper<LocalHost, GitDir> {
    let source = GitDir(host.repository().to_owned());
    Keeper::new(lab(), host, source, packs()).with_trials(Arc::new(NoAgentWraps))
}

/// Ticks the keeper `n` times over `record`, with every other agent placed,
/// and returns what its last views said of release-helper, and what the
/// placing step itself said of it at the last tick: a tick that stopped
/// before placing would have said nothing.
async fn ticks(record: &Snapshot, n: usize) -> (TempDir, String, Option<String>) {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(host(&dir, record));
    let mut because = String::new();
    for _ in 0..n {
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::Opened { .. } | Status::Failed { .. }),
            "{status:?}"
        );
        if let Some(views) = keeper.last_views()
            && let Some(view) = views
                .workloads
                .iter()
                .find(|v| v.workload == "growth/release-helper")
        {
            because.clone_from(&view.because);
        }
    }
    let said = keeper
        .agents_said()
        .get(&workload("growth/release-helper"))
        .cloned();
    (dir, because, said)
}

#[tokio::test]
async fn over_several_ticks_a_change_every_version_shares_is_left_as_placed() {
    let all = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let record = edited(&all, |t| t.replace("per: session", "per: tenant"));
    let (dir, because, said) = ticks(&record, 4).await;
    assert_eq!(pulls(&dir), 0, "no pull request opened or closed");
    let words = tenir_keeper::materialise::shared_waits(&["serve.per"]);
    assert!(
        because.contains(&format!("changed since it was placed on lab: {words};")),
        "{because}"
    );
    assert_eq!(
        said.as_deref(),
        Some(words.as_str()),
        "the placing step said it"
    );
}

#[tokio::test]
async fn over_several_ticks_a_placed_agent_no_longer_accepted_is_left_as_placed() {
    let all = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let mut files = all.files.clone();
    files.retain(|path, _| !path.starts_with("workloads/growth/release-helper/"));
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    let (dir, because, said) = ticks(&record, 4).await;
    assert_eq!(pulls(&dir), 0, "no pull request opened or closed");
    assert!(because.contains(REMOVAL_WAITS), "{because}");
    assert_eq!(
        said.as_deref(),
        Some(REMOVAL_WAITS),
        "the placing step said it"
    );
}

/// `record` with its charter as `edit` makes it.
fn with_charter(record: &Snapshot, edit: impl Fn(&str) -> String) -> Snapshot {
    let path = "charter/lab.yaml";
    let text = String::from_utf8(record.files[path].clone()).unwrap();
    let changed = edit(&text);
    assert_ne!(changed, text, "the edit changes the charter");
    with(
        record,
        &Files::from([(path.to_owned(), Some(changed.into_bytes()))]),
    )
}

/// The charter no longer lets agents run: tasks only.
fn no_agents(charter: &str) -> String {
    charter.replace(
        "  - { type: agent, sandbox: gvisor }",
        "  - { type: task, sandbox: gvisor }",
    )
}

/// The platform is planned for what is placed: ops stop
/// allowing agents while accepted agents are placed, and the plan takes
/// nothing off, not the door, a team's atespace, nor the door's identity on
/// the router's list.
#[test]
fn while_agents_are_placed_a_charter_without_agents_removes_nothing() {
    let all = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let record = with_charter(&all, no_agents);
    let planned = plan(&record, &lab(), &packs(), &inputs());
    assert!(planned.is_empty(), "{planned:#?}");
}

/// The same with only release-helper placed: growth's atespace, the door
/// and the router's identity stay for it, and growth's second agent is not
/// placed, since the charter does not allow agents; its status says so.
#[tokio::test]
async fn a_second_agent_of_a_placed_team_is_not_placed_while_the_charter_does_not_allow_agents() {
    let record = with_charter(&fixture(), no_agents);
    let planned = plan(&record, &lab(), &packs(), &inputs());
    assert!(
        !planned
            .components
            .iter()
            .any(|p| p.phase == tenir_record::platform::Phase::Remove),
        "{planned:#?}"
    );
    for settings in &planned.settings {
        for change in &settings.changes {
            let after = format!("{:?}", change.to);
            match change.parameter.as_str() {
                "routerIdentities" => panic!("the router's list changes: {change:?}"),
                "agentTeams" => assert!(after.contains("growth"), "{change:?}"),
                _ => {}
            }
        }
    }
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let (status, said) = next_said(&host, &record).await;
    assert!(
        matches!(&status, Some(Status::Materialising { .. })),
        "{status:?}"
    );
    for agent in ["growth/notes", "claims/intake"] {
        let why = &said[&workload(agent)];
        assert!(
            why.contains("the charter does not allow agents"),
            "{agent}: {why}"
        );
    }
    assert_eq!(pulls(&dir), 0);
}

/// The worker pool is sized for what is placed: an owner who lowers a
/// placed agent's `atOnce` from 10 to 2 does not shrink the pool under the
/// sessions the placed file still allows, and one who raises it gets room
/// planned before the new version is placed.
#[test]
fn the_worker_pool_is_sized_for_the_larger_of_the_placed_entry_and_the_file() {
    let all = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let lowered = edited(&all, |t| t.replace("atOnce: 10", "atOnce: 2"));
    let planned = plan(&lowered, &lab(), &packs(), &inputs());
    assert!(planned.is_empty(), "{planned:#?}");
    let raised = edited(&all, |t| t.replace("atOnce: 10", "atOnce: 14"));
    let planned = plan(&raised, &lab(), &packs(), &inputs());
    let pool = planned
        .settings
        .iter()
        .find(|s| s.component.pack.as_str() == "worker-pool")
        .unwrap_or_else(|| panic!("the pool grows: {planned:#?}"));
    let size = pool.changes.iter().find(|c| c.parameter == "size").unwrap();
    let number = |p: &Option<tenir_record::platform::Parameter>| match p {
        Some(tenir_record::platform::Parameter::Number(n)) => *n,
        other => panic!("{other:?}"),
    };
    assert_eq!(number(&size.to) - number(&size.from), 4, "{size:?}");
}

/// The pool takes the larger CPU and the larger memory of a placed entry
/// and its file too, each field by itself. release-helper is placed asking
/// more CPU, or more memory, than any other run, the draft's included, so
/// its entry sizes every worker; its owner then lowers that field in the
/// file, and the plan stays empty: the workers keep the room the placed
/// version runs in.
#[test]
fn the_worker_pool_keeps_the_placed_entry_s_larger_cpu_and_memory() {
    let worker = |record: &Snapshot, parameter: &str| {
        record.platforms[&lab()]
            .component("tenir-workers")
            .unwrap()
            .parameters[parameter]
            .clone()
    };
    for (parameter, asked, larger) in [
        ("workerCpu", "cpu: 500m", "cpu: \"3\""),
        ("workerMemory", "memory: 1Gi", "memory: 6Gi"),
    ] {
        let asking = edited(&fixture(), |t| t.replace(asked, larger));
        let placed = with(&asking, &build(&asking, &["growth/release-helper"]));
        assert_ne!(
            worker(&placed, parameter),
            worker(&fixture(), parameter),
            "the placed entry sizes the workers' {parameter}"
        );
        let planned = plan(&placed, &lab(), &packs(), &inputs());
        assert!(planned.is_empty(), "{parameter}: {planned:#?}");
        let lowered = edited(&placed, |t| t.replace(larger, asked));
        let planned = plan(&lowered, &lab(), &packs(), &inputs());
        assert!(planned.is_empty(), "{parameter} lowered: {planned:#?}");
    }
}

/// Sessions on an earlier version run at its size: after a switch to a
/// resize down, the workers keep the room of the larger earlier version
/// until it is dropped, and a next version's size counts as well. Fails
/// when the pool counts the version that serves and the file alone.
#[test]
fn the_worker_pool_keeps_room_for_an_earlier_and_a_next_version() {
    let helper = workload("growth/release-helper");
    let asking = edited(&fixture(), |t| t.replace("memory: 1Gi", "memory: 6Gi"));
    let placed = with(&asking, &build(&asking, &["growth/release-helper"]));
    let lowered = edited(&placed, |t| t.replace("memory: 6Gi", "memory: 1Gi"));
    let entry = |r: &Snapshot| {
        r.platforms[&lab()]
            .agents
            .iter()
            .find(|a| a.workload == helper)
            .cloned()
            .unwrap()
    };
    let with_entry = |r: &Snapshot, e: PlacedAgent| {
        let mut r = r.clone();
        for a in &mut r.platforms.get_mut(&lab()).unwrap().agents {
            if a.workload == helper {
                *a = e.clone();
            }
        }
        r
    };
    let file = lowered.workloads[&helper].workload.clone();
    let beside = entry(&lowered).beside(&helper, &file).unwrap();
    let switched = beside.switched().unwrap().unwrap();
    assert_eq!(switched.allocation.memory.as_str(), "1Gi");
    let planned = plan(
        &with_entry(&lowered, switched.clone()),
        &lab(),
        &packs(),
        &inputs(),
    );
    assert!(
        planned.is_empty(),
        "the earlier version keeps its room: {planned:#?}"
    );
    // Once it is dropped, the pool shrinks.
    let dropped = switched.dropped(&switched.earlier[0].name).unwrap();
    let planned = plan(&with_entry(&lowered, dropped), &lab(), &packs(), &inputs());
    assert!(
        planned
            .settings
            .iter()
            .any(|s| s.component.pack.as_str() == "worker-pool"),
        "the pool shrinks once no earlier version is left: {planned:#?}"
    );
    // A next version larger than the version that serves counts too.
    let larger = edited(&placed, |t| t.replace("memory: 6Gi", "memory: 7Gi"));
    let next_file = larger.workloads[&helper].workload.clone();
    let with_next = entry(&placed).beside(&helper, &next_file).unwrap();
    let mut serving_file = with_entry(&larger, with_next);
    serving_file
        .workloads
        .get_mut(&helper)
        .unwrap()
        .workload
        .allocation
        .as_mut()
        .unwrap()
        .memory = tenir_record::values::Quantity::parse("6Gi").unwrap();
    let planned = plan(&serving_file, &lab(), &packs(), &inputs());
    assert!(
        planned
            .settings
            .iter()
            .any(|s| s.component.pack.as_str() == "worker-pool"),
        "the next version's size grows the pool: {planned:#?}"
    );
}

/// A trial runner that cannot wrap a task's image.
struct TaskWrapsFail;

impl Trials for TaskWrapsFail {
    fn wrap<'a>(
        &'a self,
        _key: &'a str,
        _image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Wrap> + Send + 'a>> {
        Box::pin(async { Wrap::Failed("its image cannot be wrapped: no such manifest".into()) })
    }

    fn clean_wrap<'a>(&'a self, _key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn advance<'a>(
        &'a self,
        _declaration: &'a Declaration,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Progress> + Send + 'a>> {
        Box::pin(async { Progress::Running })
    }

    fn clean<'a>(
        &'a self,
        _declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

/// A placed agent whose owner changed it waits, and says so in its own
/// status; a task whose image cannot be wrapped is still the keeper's
/// answer.
#[tokio::test]
async fn a_waiting_placed_agent_does_not_hide_a_task_s_failure() {
    let all = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let changed = edited(&all, |t| t.replace("per: session", "per: tenant"));
    let mut files = Files::new();
    files.insert(
        "workloads/growth/triage/workload.yaml".into(),
        Some(
            b"kind: Workload
version: v1alpha1
type: task
team: growth
image: ghcr.io/acme/triage@sha256:3333333333333333333333333333333333333333333333333333333333333333
run: { finishWithin: 5m }
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
"
            .to_vec(),
        ),
    );
    let mut record = with_charter(&with(&changed, &files), |c| {
        c.replace(
            "  - { type: agent, sandbox: gvisor }",
            "  - { type: agent, sandbox: gvisor }\n  - { type: task, sandbox: gvisor }",
        )
    });
    // AX is there, so the task's failure is its wrap's, and no wait for AX.
    with_ax(&mut record);
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let packs = packs();
    let planned = plan(&record, &lab(), &packs, &inputs());
    let pending = pending(&record, &lab(), &planned);
    let mut said = BTreeMap::new();
    let status = materialise(
        &host,
        &TaskWrapsFail,
        &record,
        &lab(),
        &record.platforms[&lab()],
        &packs,
        "tenir/",
        &Closed::default(),
        &pending,
        &mut said,
    )
    .await
    .unwrap();
    assert!(
        matches!(&status, Some(Status::Materialising { workload, why })
            if workload == "growth/triage" && why.contains("cannot be wrapped")),
        "{status:?}"
    );
    assert_eq!(
        said.get(&workload("growth/release-helper")).cloned(),
        Some(tenir_keeper::materialise::shared_waits(&["serve.per"]))
    );
}

/// The platform's AX at the version this release pins.
fn with_ax(record: &mut Snapshot) {
    let pinned = packs().get("ax").unwrap().pin.version().to_owned();
    record
        .platforms
        .get_mut(&lab())
        .unwrap()
        .components
        .push(tenir_record::platform::Component {
            name: Name::new("ax").unwrap(),
            pack: Name::new("ax").unwrap(),
            version: pinned,
            parameters: BTreeMap::new(),
            reason: "Tasks are AX tasks.".into(),
            workloads: Vec::new(),
            pin: None,
            change: None,
        });
}

/// A platform with an agent placed and a task accepted, whose AX install
/// failed its server step and was undone, so the platform has no AX and an
/// open decision asks ops to retry it or leave it out. The task waits with
/// words that say so, and is never wrapped or placed: the keeper never
/// writes a platform file its own render refuses. The plan still asks for
/// AX's install, which the open decision holds back until ops answer it;
/// once they answer retry, it holds AX back no more.
#[tokio::test]
async fn a_task_waits_for_ax_when_its_install_failed_and_was_undone() {
    let all = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let pinned = packs().get("ax").unwrap().pin.version().to_owned();
    let decision = |answer: &str| {
        format!(
            "kind: Decision
version: v1alpha1
cluster: lab
owner: ops
cause: check/ax/{pinned}/server
question: The server step of ax {pinned} failed its checks.
options:
  - id: retry
    summary: Run the server step again.
    cost: Its Jobs run once more.
  - id: leave
    summary: Leave ax out for now.
    cost: The workloads that need it do not run.
fallback: ax stays out of the platform.
openedAt: 2026-12-17T04:44:52Z
{answer}"
        )
    };
    let task = b"kind: Workload
version: v1alpha1
type: task
team: growth
image: ghcr.io/acme/triage@sha256:3333333333333333333333333333333333333333333333333333333333333333
run: { finishWithin: 5m }
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
"
    .to_vec();
    let record_with = |answer: &str| {
        let mut files = Files::new();
        files.insert(
            "workloads/growth/triage/workload.yaml".into(),
            Some(task.clone()),
        );
        files.insert(
            format!("decisions/install-ax-{pinned}-server-check.yaml"),
            Some(decision(answer).into_bytes()),
        );
        with_charter(&with(&all, &files), |c| {
            c.replace(
                "  - { type: agent, sandbox: gvisor }",
                "  - { type: agent, sandbox: gvisor }\n  - { type: task, sandbox: gvisor }",
            )
        })
    };
    let record = record_with("");
    assert!(
        !record.platforms[&lab()]
            .components
            .iter()
            .any(|c| c.pack.as_str() == "ax"),
        "the platform has AX"
    );
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let packs = packs();
    let planned = plan(&record, &lab(), &packs, &inputs());
    let pending = pending(&record, &lab(), &planned);
    let mut said = BTreeMap::new();
    let status = materialise(
        &host,
        &TaskWrapsFail,
        &record,
        &lab(),
        &record.platforms[&lab()],
        &packs,
        "tenir/",
        &Closed::default(),
        &pending,
        &mut said,
    )
    .await
    .expect("no failure: the task waits");
    match &status {
        Some(Status::Materialising { workload, why }) => {
            assert_eq!(workload, "growth/triage");
            assert!(
                why.starts_with(tenir_keeper::materialise::AX_ABSENT)
                    && why.contains("ops' answer"),
                "{why}"
            );
        }
        other => panic!("the task does not wait for AX: {other:?}"),
    }
    assert!(host.all_open_changes().await.unwrap().is_empty());
    assert!(
        planned
            .components
            .iter()
            .any(|p| p.component.pack.as_str() == "ax"),
        "the plan does not ask for AX's install: {:?}",
        planned.components
    );
    assert!(tenir_keeper::execute::held_back(&record, &lab(), "ax"));

    // Once ops answer retry, the decision holds AX back no more.
    let answered = record_with("answer: { option: retry, by: avery, at: 2026-12-17T05:00:00Z }\n");
    assert!(!tenir_keeper::execute::held_back(&answered, &lab(), "ax"));
    assert!(!tenir_keeper::execute::left(
        &answered,
        &lab(),
        "ax",
        &pinned
    ));
}

/// An agent already placed whose entry no longer renders, as a stricter
/// release could make it: the failure names that agent, the others wait
/// for it without taking its error as theirs, and nothing opens.
#[tokio::test]
async fn a_placed_entry_that_no_longer_renders_is_that_agent_s_failure_alone() {
    let record = fixture();
    let path = "platform/lab/platform.yaml";
    let text = String::from_utf8(record.files[path].clone()).unwrap();
    let broken = text.replace("model: growth-openai", "model: growth-nowhere");
    assert_ne!(broken, text);
    // Its file was accepted so too, under a release that rendered it: the
    // entry is the accepted file, and nothing places it again.
    let record = with(
        &record,
        &Files::from([(path.to_owned(), Some(broken.into_bytes()))]),
    );
    let record = edited(&record, |t| {
        t.replace("model: growth-openai", "model: growth-nowhere")
    });
    let error =
        tenir_keeper::execute::platform_files(&record, &lab(), &packs(), &record.platforms[&lab()])
            .unwrap_err();
    assert!(
        error.starts_with("the placed agent growth/release-helper no longer renders")
            && error.contains("growth-nowhere"),
        "{error}"
    );
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let (status, said) = next_said(&host, &record).await;
    assert!(
        matches!(&status, Some(Status::Materialising { workload, why })
            if workload == "growth/release-helper" && why.contains("growth-nowhere")),
        "{status:?}"
    );
    let own = &said[&workload("growth/release-helper")];
    assert!(own.contains("growth-nowhere"), "{own}");
    for agent in ["claims/intake", "growth/notes"] {
        let why = &said[&workload(agent)];
        assert!(
            why.contains("waits until the placed agent growth/release-helper renders again")
                && !why.contains("growth-nowhere"),
            "{agent}: {why}"
        );
    }
    assert_eq!(pulls(&dir), 0);
}

/// A placed entry that no longer renders, found while an agent is tried,
/// does not take the place of a failure recorded earlier in the same pass:
/// a task before it in the record's order that cannot be wrapped is still
/// the keeper's answer, and the broken agent still says its own error.
#[tokio::test]
async fn a_placed_entry_that_no_longer_renders_does_not_hide_an_earlier_task_s_failure() {
    // `claims/billing`, a task, comes before every agent still to place,
    // on a platform built for it and release-helper, AX included.
    let record = with_charter(&fixture(), |c| {
        c.replace(
            "  - { type: agent, sandbox: gvisor }",
            "  - { type: agent, sandbox: gvisor }\n  - { type: task, sandbox: gvisor }",
        )
    });
    let task = Files::from([(
        "workloads/claims/billing/workload.yaml".to_owned(),
        Some(
            b"kind: Workload
version: v1alpha1
type: task
team: claims
image: ghcr.io/acme/billing@sha256:4444444444444444444444444444444444444444444444444444444444444444
run: { finishWithin: 5m }
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
"
            .to_vec(),
        ),
    )]);
    let record = with(&record, &task);
    let record = with(&record, &build(&record, &["growth/release-helper"]));
    let path = "platform/lab/platform.yaml";
    let text = String::from_utf8(record.files[path].clone()).unwrap();
    let broken = text.replace("model: growth-openai", "model: growth-nowhere");
    assert_ne!(broken, text);
    // Its file was accepted so too, under a release that rendered it: the
    // entry is the accepted file, and nothing places it again.
    let record = with(
        &record,
        &Files::from([(path.to_owned(), Some(broken.into_bytes()))]),
    );
    let record = edited(&record, |t| {
        t.replace("model: growth-openai", "model: growth-nowhere")
    });
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let packs = packs();
    let planned = plan(&record, &lab(), &packs, &inputs());
    let pending = pending(&record, &lab(), &planned);
    let mut said = BTreeMap::new();
    let status = materialise(
        &host,
        &TaskWrapsFail,
        &record,
        &lab(),
        &record.platforms[&lab()],
        &packs,
        "tenir/",
        &Closed::default(),
        &pending,
        &mut said,
    )
    .await
    .unwrap();
    assert!(
        matches!(&status, Some(Status::Materialising { workload, why })
            if workload == "claims/billing" && why.contains("cannot be wrapped")),
        "{status:?}"
    );
    let own = &said[&workload("growth/release-helper")];
    assert!(own.contains("growth-nowhere"), "{own}");
    let intake = &said[&workload("claims/intake")];
    assert!(
        intake.contains("waits until the placed agent growth/release-helper renders again"),
        "{intake}"
    );
    assert_eq!(pulls(&dir), 0);
}

/// The fixture with a task beside its agents, the charter allowing both,
/// built with release-helper placed: AX is installed, and the router lists
/// AX's server and the door.
fn a_task_beside_a_placed_agent() -> Snapshot {
    let record = with_charter(&fixture(), |c| {
        c.replace(
            "  - { type: agent, sandbox: gvisor }",
            "  - { type: agent, sandbox: gvisor }\n  - { type: task, sandbox: gvisor }",
        )
    });
    let task = Files::from([(
        "workloads/growth/triage/workload.yaml".to_owned(),
        Some(
            b"kind: Workload
version: v1alpha1
type: task
team: growth
image: ghcr.io/acme/triage@sha256:3333333333333333333333333333333333333333333333333333333333333333
run: { finishWithin: 5m }
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
"
            .to_vec(),
        ),
    )]);
    let record = with(&record, &task);
    with(&record, &build(&record, &["growth/release-helper"]))
}

const AX_IDENTITY: &str = "spiffe://cluster.local/ns/ax-system/sa/ax-server";
const DOOR_IDENTITY: &str = "spiffe://cluster.local/ns/tenir-door/sa/door";

fn router_list(record: &Snapshot) -> String {
    match record.platforms[&lab()]
        .component("agent-substrate")
        .unwrap()
        .parameters
        .get("routerIdentities")
    {
        Some(tenir_record::platform::Parameter::Text(t)) => t.clone(),
        other => panic!("{other:?}"),
    }
}

/// A placed agent beside tasks, once the charter no longer allows agents:
/// the router's list keeps AX's identity and the door's, and nothing is
/// removed.
#[test]
fn a_placed_agent_beside_tasks_keeps_ax_and_the_door_on_the_router_s_list() {
    let record = a_task_beside_a_placed_agent();
    let list = router_list(&record);
    assert!(
        list.contains(AX_IDENTITY) && list.contains(DOOR_IDENTITY),
        "{list}"
    );
    let planned = plan(&record, &lab(), &packs(), &inputs());
    assert!(planned.is_empty(), "{planned:#?}");
    let tasks_only = with_charter(&record, |c| {
        c.replace("  - { type: agent, sandbox: gvisor }\n", "")
    });
    let planned = plan(&tasks_only, &lab(), &packs(), &inputs());
    assert!(
        !planned
            .components
            .iter()
            .any(|p| p.phase == tenir_record::platform::Phase::Remove),
        "{planned:#?}"
    );
    for settings in &planned.settings {
        assert!(
            !settings
                .changes
                .iter()
                .any(|c| c.parameter == "routerIdentities"),
            "the router's list changes: {settings:#?}"
        );
    }
}

/// The last task retires while an agent is placed: AX goes, and AX's
/// server leaves the router's list; the door, growth's atespace, the
/// worker pool and Agent Substrate stay.
#[test]
fn the_last_task_retires_while_an_agent_is_placed() {
    let record = a_task_beside_a_placed_agent();
    let retired = with(
        &record,
        &Files::from([("workloads/growth/triage/workload.yaml".to_owned(), None)]),
    );
    let planned = plan(&retired, &lab(), &packs(), &inputs());
    let changed: Vec<(String, tenir_record::platform::Phase)> = planned
        .components
        .iter()
        .map(|p| (p.component.name.to_string(), p.phase))
        .collect();
    assert_eq!(
        changed,
        [("ax".to_owned(), tenir_record::platform::Phase::Remove)],
        "{planned:#?}"
    );
    let substrate = planned
        .settings
        .iter()
        .find(|s| s.component.name.as_str() == "agent-substrate")
        .unwrap_or_else(|| panic!("AX leaves the router's list: {planned:#?}"));
    let list = match substrate.component.parameters.get("routerIdentities") {
        Some(tenir_record::platform::Parameter::Text(t)) => t.clone(),
        other => panic!("{other:?}"),
    };
    assert!(
        list.contains(DOOR_IDENTITY) && !list.contains(AX_IDENTITY),
        "{list}"
    );
    assert!(
        !substrate
            .changes
            .iter()
            .any(|c| c.parameter == "agentTeams"),
        "growth's atespace stays: {substrate:#?}"
    );
}

/// A checker that sees pods wait to pull in the namespaces it names, and
/// keeps which namespaces it was asked about.
#[derive(Default)]
struct PullsStuck {
    stuck: Vec<String>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl tenir_keeper::execute::Checker for PullsStuck {
    async fn check(
        &self,
        _: &Name,
        _: &tenir_record::platform::Component,
        _: &tenir_packs::model::Pack,
        _: &tenir_packs::model::Step,
    ) -> Vec<tenir_record::changelog::CheckRecord> {
        Vec::new()
    }

    async fn driver_pull_wait(&self, namespace: &str, secret: &str, image: &str) -> Option<String> {
        self.asked.lock().unwrap().push(namespace.to_owned());
        self.stuck.iter().any(|n| n == namespace).then(|| {
            tenir_keeper::checks::platform::driver_pull_wait_words(
                namespace,
                secret,
                &[(
                    tenir_keeper::checks::platform::PullWait {
                        pod: "session-driver-0".into(),
                        container: "session-driver".into(),
                        image: image.into(),
                        reason: "ErrImagePull".into(),
                        message: "401 Unauthorized".into(),
                    },
                    tenir_keeper::checks::platform::PullCause::Refused("401 Unauthorized".into()),
                )],
            )
        })
    }
}

/// The fixture's charter names a registry and its pull Secret.
fn with_a_pull_secret(c: &str) -> String {
    c.replace(
        "  registry: ghcr.io/acme/agents\n",
        "registry:\n  wraps: ghcr.io/acme/agents\n  pushSecret: acme-registry-push\n  pullSecret: acme-registry-pull\n",
    )
}

/// The fixture with `placed` placed under a charter that `edit` changes,
/// rendered under that charter.
fn placed_under(placed: &[&str], edit: impl Fn(&str) -> String) -> Snapshot {
    let record = with_charter(&fixture(), edit);
    let files = build(&record, placed);
    with(&record, &files)
}

async fn said_after_ticks(
    record: &Snapshot,
    stuck: &[&str],
) -> (BTreeMap<WorkloadRef, String>, Vec<String>) {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(host(&dir, record)).with(
        tenir_keeper::NoEngine,
        PullsStuck {
            stuck: stuck.iter().map(|s| (*s).to_owned()).collect(),
            ..PullsStuck::default()
        },
        inputs(),
    );
    for _ in 0..2 {
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::Opened { .. } | Status::Failed { .. }),
            "{status:?}"
        );
    }
    let asked = keeper.checker.asked.lock().unwrap().clone();
    (keeper.agents_said(), asked)
}

#[tokio::test]
async fn a_pull_secret_missing_in_a_team_s_runs_namespace_is_said_in_its_agents_status() {
    let record = placed_under(
        &["claims/intake", "growth/notes", "growth/release-helper"],
        with_a_pull_secret,
    );
    let (said, asked) = said_after_ticks(&record, &["tenir-runs-growth"]).await;
    for agent in ["growth/notes", "growth/release-helper"] {
        let words = said
            .get(&workload(agent))
            .unwrap_or_else(|| panic!("{agent}: {said:#?}"));
        assert_eq!(
            words,
            "its team's session driver waits until its pods can pull Tenir's image: pod session-driver-0 (session-driver) in namespace tenir-runs-growth cannot pull ghcr.io/tenir-dev/tenir:0.9.0: 401 Unauthorized. The charter's registry.pullSecret names the Secret acme-registry-pull: if it is not in namespace tenir-runs-growth, the user makes it there (Tenir writes none); the pull is retried by itself"
        );
    }
    assert!(!said.contains_key(&workload("claims/intake")), "{said:#?}");
    // One look for each team, not for each agent, in each of the two ticks.
    assert_eq!(
        asked,
        [
            "tenir-runs-claims",
            "tenir-runs-growth",
            "tenir-runs-claims",
            "tenir-runs-growth"
        ],
    );
}

#[tokio::test]
async fn with_no_pull_secret_in_the_charter_no_runs_namespace_is_looked_at() {
    let record = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let (said, asked) = said_after_ticks(&record, &["tenir-runs-growth"]).await;
    assert!(said.is_empty(), "{said:#?}");
    assert!(asked.is_empty(), "{asked:?}");
}

/// A driver that cannot pull is that team's agents' wait, said in their own
/// status. A task whose image cannot be wrapped is still the keeper's answer.
#[tokio::test]
async fn a_pull_wait_does_not_hide_a_task_s_failure() {
    let chartered = with_charter(&fixture(), |c| {
        with_a_pull_secret(c).replace(
            "  - { type: agent, sandbox: gvisor }",
            "  - { type: agent, sandbox: gvisor }\n  - { type: task, sandbox: gvisor }",
        )
    });
    let mut files = Files::new();
    files.insert(
        "workloads/growth/triage/workload.yaml".into(),
        Some(
            b"kind: Workload
version: v1alpha1
type: task
team: growth
image: ghcr.io/acme/triage@sha256:3333333333333333333333333333333333333333333333333333333333333333
run: { finishWithin: 5m }
allocation: { cpu: 500m, memory: 1Gi, atOnce: 1 }
"
            .to_vec(),
        ),
    );
    let accepted = with(&chartered, &files);
    // Planned and rendered with the task accepted, so that the platform is
    // as the plan wants it and only the task's wrap is left to do.
    let record = with(
        &accepted,
        &build(
            &accepted,
            &["claims/intake", "growth/notes", "growth/release-helper"],
        ),
    );
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(lab(), host, source, packs())
        .with_trials(Arc::new(TaskWrapsFail))
        .with(
            tenir_keeper::NoEngine,
            PullsStuck {
                stuck: vec!["tenir-runs-growth".into()],
                ..PullsStuck::default()
            },
            inputs(),
        );
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Materialising { workload, why }
            if workload == "growth/triage" && why.contains("cannot be wrapped")),
        "{status:?}"
    );
    let said = keeper.agents_said();
    assert!(
        said[&workload("growth/notes")].contains("namespace tenir-runs-growth"),
        "{said:#?}"
    );
}

/// A cluster as the keeper's real platform checks see it, for the door and
/// the teams' session drivers: two door pods, each holding the routes
/// version a test sets, and the agents' ConfigMaps as a test sets them.
/// Every read of a namespace is kept.
#[derive(Clone, Default)]
struct Door {
    /// Each door pod's name and the routes version its Envoy holds.
    pods: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// The agents' files as their ConfigMaps hold them, by namespace and name.
    files: Arc<std::sync::Mutex<BTreeMap<(String, String), String>>>,
    /// The namespace of every read, in order.
    reads: Arc<std::sync::Mutex<Vec<String>>>,
    /// What each namespace holds that a wait can be told from.
    seen: Arc<std::sync::Mutex<BTreeMap<String, tenir_keeper::checks::waits::Seen>>>,
    /// The template of each actor Agent Substrate holds in each atespace;
    /// none read when unset.
    actors: Arc<std::sync::Mutex<Option<ActorsByAtespace>>>,
}

/// The template of each actor, by atespace.
type ActorsByAtespace = BTreeMap<String, Vec<String>>;

impl Door {
    fn read(&self, namespace: &str) {
        self.reads.lock().unwrap().push(namespace.to_owned());
    }

    /// Both door pods hold `a` and `b`.
    fn holding(&self, a: &str, b: &str) {
        *self.pods.lock().unwrap() = vec![
            ("door-7d9f-a".into(), a.into()),
            ("door-7d9f-b".into(), b.into()),
        ];
    }

    /// Every placed agent's ConfigMap holds the file `record` renders.
    fn files_of(&self, record: &Snapshot) {
        let mut files = self.files.lock().unwrap();
        for placed in &record.platforms[&lab()].agents {
            let w = &placed.workload;
            files.insert(
                (format!("tenir-runs-{}", w.team), w.name.to_string()),
                agent_file(record, w),
            );
        }
    }

    fn door_reads(&self) -> usize {
        self.reads
            .lock()
            .unwrap()
            .iter()
            .filter(|n| *n == "tenir-door")
            .count()
    }
}

/// The file the record renders for a placed agent, as its ConfigMap holds it.
fn agent_file(record: &Snapshot, w: &WorkloadRef) -> String {
    let path = format!("platform/lab/apps/{}/{}.yaml", w.team, w.name);
    let text = std::str::from_utf8(&record.files[&path]).unwrap();
    let documents: Vec<serde_json::Value> = serde_saphyr::from_multiple(text).unwrap();
    documents[0]["data"]["agent.yaml"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The routes version the record's head renders for its door.
fn routes(record: &Snapshot) -> String {
    tenir_packs::render::door::routes_version(&record.platforms[&lab()], &packs())
}

impl tenir_keeper::checks::platform::Probe for Door {
    async fn for_models(
        &self,
        _: &tenir_cluster::for_models::Asked,
    ) -> Result<tenir_cluster::for_models::Seen, String> {
        Err("no model is planned here".into())
    }
    async fn actor_templates(&self, atespace: &str) -> Result<Vec<String>, String> {
        self.actors
            .lock()
            .unwrap()
            .as_ref()
            .map(|a| a.get(atespace).cloned().unwrap_or_default())
            .ok_or_else(|| "Agent Substrate's API does not answer".to_owned())
    }

    /// Every team's session driver has its first replica ready.
    async fn ready_pods(&self, _: &str, _: &str) -> Result<Vec<String>, String> {
        Ok(vec!["session-driver-0".into()])
    }
    /// Every team's session driver holds a lease it renews: each read
    /// finds it written again.
    async fn lease(
        &self,
        _: &str,
        _: &str,
    ) -> Result<Option<tenir_keeper::checks::platform::LeaseRead>, String> {
        static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let version = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Some(tenir_keeper::checks::platform::LeaseRead {
            holder: "session-driver-0".into(),
            version: version.to_string(),
            seconds: Some(15),
        }))
    }
    async fn capacity(&self) -> Result<tenir_keeper::checks::platform::Room, String> {
        Ok(nodes(&[("kind-control-plane", 3050, 8 << 10)]))
    }
    async fn seen(&self, namespace: &str) -> Result<tenir_keeper::checks::waits::Seen, String> {
        self.read(namespace);
        Ok(self
            .seen
            .lock()
            .unwrap()
            .get(namespace)
            .cloned()
            .unwrap_or_default())
    }
    async fn workload(
        &self,
        _: tenir_packs::model::WorkloadKind,
        namespace: &str,
        _: &str,
    ) -> Result<Option<tenir_keeper::checks::platform::Workload>, String> {
        self.read(namespace);
        Ok(Some(tenir_keeper::checks::platform::Workload {
            wanted: 2,
            ready: 2,
            images: Vec::new(),
            pre_stop_sleeps: BTreeMap::new(),
        }))
    }
    async fn missing_crds(&self, _: &[String]) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    async fn trust_bundles(&self, _: &str) -> Result<usize, String> {
        Ok(1)
    }
    async fn http(
        &self,
        namespace: &str,
        _: &str,
        _: u16,
        _: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        self.read(namespace);
        Ok(Ok((200, String::new())))
    }
    async fn job(
        &self,
        _: &str,
        _: &str,
    ) -> Result<Option<tenir_keeper::checks::platform::JobState>, String> {
        Ok(Some(tenir_keeper::checks::platform::JobState::Complete))
    }
    async fn canary(&self) -> Result<Result<String, String>, String> {
        Ok(Ok("the canary started".into()))
    }
    async fn objects(
        &self,
        _: &str,
    ) -> Result<Vec<tenir_keeper::checks::platform::LiveObject>, String> {
        Ok(Vec::new())
    }
    async fn pools(
        &self,
        _: &str,
    ) -> Result<Vec<tenir_keeper::checks::platform::PoolState>, String> {
        Ok(Vec::new())
    }
    async fn rolls(
        &self,
        _: &str,
    ) -> Result<Vec<(String, tenir_keeper::checks::platform::RollState)>, String> {
        Ok(Vec::new())
    }
    async fn config_value(
        &self,
        namespace: &str,
        name: &str,
        _: &str,
    ) -> Result<Option<String>, String> {
        self.read(namespace);
        Ok(self
            .files
            .lock()
            .unwrap()
            .get(&(namespace.to_owned(), name.to_owned()))
            .cloned())
    }
    async fn endpoints(
        &self,
        namespace: &str,
        _: &str,
        port: u16,
    ) -> Result<Vec<tenir_keeper::checks::platform::PodAddress>, String> {
        self.read(namespace);
        Ok(self
            .pods
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, (pod, _))| tenir_keeper::checks::platform::PodAddress {
                pod: pod.clone(),
                address: format!("10.0.0.{}", i + 1),
                port,
            })
            .collect())
    }
    async fn http_at(
        &self,
        _: &str,
        pod: &tenir_keeper::checks::platform::PodAddress,
        path: &str,
    ) -> Result<Result<(u16, String), String>, String> {
        self.read("tenir-door");
        let held = self
            .pods
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| *p == pod.pod)
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        Ok(Ok(match path.strip_prefix("/routes/") {
            Some(version) if version == held => (200, String::new()),
            Some(_) => (404, String::new()),
            None => (
                200,
                format!(
                    "{}: \"{held}\"\n{}: \"{held}\"\n",
                    tenir_packs::render::door::LISTENERS_READOUT,
                    tenir_packs::render::door::CLUSTERS_READOUT
                ),
            ),
        }))
    }
}

type DoorKeeper = Keeper<
    LocalHost,
    GitDir,
    tenir_keeper::NoEngine,
    tenir_keeper::checks::platform::PlatformChecks<Door>,
>;

/// A keeper over `record` whose checker is the keeper's own platform
/// checks, on `door`, each check asked once.
fn door_keeper(dir: &TempDir, record: &Snapshot, door: &Door) -> DoorKeeper {
    door_keeper_with(dir, record, door, inputs())
}

/// The same, with `inputs` for the planner.
fn door_keeper_with(dir: &TempDir, record: &Snapshot, door: &Door, inputs: Inputs) -> DoorKeeper {
    let mut checks = tenir_keeper::checks::platform::PlatformChecks::new(door.clone());
    checks.attempts = 1;
    checks.pause = std::time::Duration::ZERO;
    let mut keeper = keeper(host(dir, record)).with(tenir_keeper::NoEngine, checks, inputs);
    keeper.driver_pass = std::time::Duration::ZERO;
    keeper
}

/// What the keeper's last views said of `agent`.
fn because(keeper: &DoorKeeper, agent: &str) -> String {
    keeper
        .last_views()
        .expect("the tick's views")
        .workloads
        .iter()
        .find(|v| v.workload == agent)
        .unwrap_or_else(|| panic!("{agent} has a view"))
        .because
        .clone()
}

/// The fixture with its three agents placed: the record just after the
/// last placement merged.
fn all_placed() -> Snapshot {
    placed(&["claims/intake", "growth/notes", "growth/release-helper"])
}

#[tokio::test]
async fn a_placement_whose_routes_one_door_pod_lacks_is_not_placed_and_the_keeper_is_not_idle() {
    let record = all_placed();
    let version = routes(&record);
    let door = Door::default();
    door.holding(&version, "routes-before");
    door.files_of(&record);
    let dir = TempDir::new().unwrap();
    let keeper = door_keeper(&dir, &record, &door);
    let status = keeper.tick().await;
    let lag = format!(
        "1 of the 2 pods behind Service tenir-door/door-status's port 8090 does not hold the routes of the record's head, {version}: door-7d9f-b (10.0.0.2:8090/routes/{version}) answered 404"
    );
    assert_eq!(
        status,
        Status::Materialising {
            workload: "claims/intake".into(),
            why: format!("it waits for the door to serve it: {lag}"),
        }
    );
    assert_eq!(pulls(&dir), 0, "no pull request opened");
    assert_eq!(
        because(&keeper, "growth/notes"),
        format!(
            "accepted without scenarios; placed on lab: it waits for the door to serve it: {lag}"
        )
    );
    // A later tick asks again, once, and goes on waiting.
    let reads = door.door_reads();
    assert!(matches!(keeper.tick().await, Status::Materialising { .. }));
    assert_eq!(door.door_reads(), 2 * reads, "one look again, no more");
}

#[tokio::test]
async fn once_every_door_pod_holds_the_new_routes_the_agent_is_placed_and_the_keeper_idle() {
    let record = all_placed();
    let version = routes(&record);
    let door = Door::default();
    door.holding(&version, "routes-before");
    door.files_of(&record);
    let dir = TempDir::new().unwrap();
    let keeper = door_keeper(&dir, &record, &door);
    assert!(matches!(keeper.tick().await, Status::Materialising { .. }));
    door.holding(&version, &version);
    let status = keeper.tick().await;
    assert!(matches!(status, Status::Idle { .. }), "{status:?}");
    let notes = because(&keeper, "growth/notes");
    assert!(
        notes
            .strip_prefix("accepted without scenarios; placed on lab: ")
            .is_some_and(|said| seen_served(said, &version)),
        "{notes}"
    );
    // What served is not asked again.
    let reads = door.reads.lock().unwrap().len();
    assert!(matches!(keeper.tick().await, Status::Idle { .. }));
    assert_eq!(
        door.reads.lock().unwrap().len(),
        reads,
        "no read once served"
    );
}

#[tokio::test]
async fn an_agent_whose_driver_has_not_had_two_passes_with_its_file_waits() {
    let record = all_placed();
    let version = routes(&record);
    let door = Door::default();
    door.holding(&version, &version);
    door.files_of(&record);
    door.files
        .lock()
        .unwrap()
        .remove(&("tenir-runs-growth".to_owned(), "notes".to_owned()));
    let dir = TempDir::new().unwrap();
    let mut keeper = door_keeper(&dir, &record, &door);
    keeper.driver_pass = std::time::Duration::from_secs(3600);
    let status = keeper.tick().await;
    let Status::Materialising { workload, why } = &status else {
        panic!("{status:?}");
    };
    // The first agent's ConfigMap holds its file, and the driver has not
    // had a pass since.
    assert_eq!(workload, "claims/intake");
    assert!(
        why.starts_with("it waits for the door to serve it: its team's session driver has not had time to read its file yet: ConfigMap tenir-runs-claims/intake holds the file of the record's head, and Deployment tenir-runs-claims/session-driver has 2 of 2 ready, since ")
            && why.ends_with(", and the keeper waits two of the driver's passes, 7200 s, since the driver says nothing of what it read"),
        "{why}"
    );
    assert_eq!(
        keeper.agents_said()[&WorkloadRef::parse("growth/notes").unwrap()],
        "it waits for the door to serve it: ConfigMap tenir-runs-growth/notes has no agent.yaml yet"
    );
}

#[tokio::test]
async fn a_door_that_does_not_serve_a_placed_agent_in_time_is_said_with_the_pod_that_lags() {
    let record = all_placed();
    let version = routes(&record);
    let door = Door::default();
    door.holding("routes-before", &version);
    door.files_of(&record);
    let dir = TempDir::new().unwrap();
    let mut keeper = door_keeper(&dir, &record, &door);
    keeper.apply_within = std::time::Duration::ZERO;
    let status = keeper.tick().await;
    let Status::Materialising { workload, why } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(workload, "claims/intake");
    assert!(
        why.starts_with("the door did not serve it within 0m of ")
            && why.contains(", when the keeper first saw it wait, and ops are not told (the keeper has no notifier): 1 of the 2 pods behind Service tenir-door/door-status's port 8090 does not hold the routes of the record's head")
            && why.ends_with(&format!("door-7d9f-a (10.0.0.1:8090/routes/{version}) answered 404")),
        "{why}"
    );
    // Still a wait: once the door serves, it is placed.
    door.holding(&version, &version);
    assert!(matches!(keeper.tick().await, Status::Idle { .. }));
}

#[tokio::test]
async fn a_platform_with_tasks_only_reads_neither_the_door_nor_a_driver() {
    let (record, errors) = Snapshot::from_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/materialised"),
    )
    .expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(record.platforms[&lab()].agents.is_empty());
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    // The fixture's record does not carry Tenir itself.
    let planner = Inputs {
        also: Vec::new(),
        ..inputs()
    };
    let keeper = door_keeper_with(&dir, &record, &door, planner);
    for _ in 0..2 {
        let status = keeper.tick().await;
        // The tick reached the placing step, and went idle there.
        assert!(matches!(status, Status::Idle { .. }), "{status:?}");
    }
    let reads = door.reads.lock().unwrap().clone();
    assert!(
        !reads
            .iter()
            .any(|n| n == "tenir-door" || n.starts_with("tenir-runs-")),
        "{reads:?}"
    );
    assert!(keeper.agents_said().is_empty());
}

/// A checker that asks nothing but the nodes' room, which it gives as a
/// test sets it, and counts how often it was asked.
#[derive(Default)]
struct Roomy {
    room: std::sync::Mutex<Option<tenir_keeper::checks::platform::Room>>,
    asked: std::sync::atomic::AtomicUsize,
}

impl tenir_keeper::execute::Checker for Roomy {
    async fn check(
        &self,
        _: &Name,
        _: &tenir_record::platform::Component,
        _: &tenir_packs::model::Pack,
        _: &tenir_packs::model::Step,
    ) -> Vec<tenir_record::changelog::CheckRecord> {
        Vec::new()
    }

    async fn capacity(&self) -> Option<tenir_keeper::checks::platform::Room> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.room.lock().unwrap().clone()
    }
}

/// Schedulable nodes, each named and with the CPU and memory it has free
/// beside what a kind node's own pods request, as on the suite's.
fn nodes(free: &[(&str, u128, u128)]) -> tenir_keeper::checks::platform::Room {
    use tenir_keeper::checks::platform::{NodeRoom, Room};
    let (cpu, mib) = free
        .iter()
        .fold((0, 0), |(c, m), (_, cpu, mib)| (c + cpu, m + mib));
    let n = free.len() as u128;
    Room {
        capacity: tenir_packs::requirements::Capacity {
            allocatable_cpu_millis: cpu + 950 * n,
            allocatable_memory_bytes: (mib + 512 * n) << 20,
            requested_cpu_millis: 950 * n,
            requested_memory_bytes: (512 * n) << 20,
            taking_pods: free.len(),
            held_back: Vec::new(),
        },
        nodes: free
            .iter()
            .map(|(node, cpu, mib)| NodeRoom {
                node: (*node).to_owned(),
                free_cpu_millis: *cpu,
                free_memory_bytes: mib << 20,
            })
            .collect(),
    }
}

/// `record` before its first build: Argo CD and Tenir alone, as `tenir
/// install` applied them.
fn before_the_build_of(record: &Snapshot) -> Snapshot {
    let mut platform = record.platforms[&lab()].clone();
    platform
        .components
        .retain(|c| ["argo-cd", "tenir"].contains(&c.pack.as_str()));
    platform.agents.clear();
    platform.workloads.clear();
    let files = tenir_keeper::execute::platform_files(record, &lab(), &packs(), &platform).unwrap();
    with(record, &files)
}

/// The fixture before its first build, its three agents accepted.
fn before_the_build() -> Snapshot {
    before_the_build_of(&fixture())
}

/// What the first tick over `record` did, with `room` as the nodes' room:
/// its status, the body of the pull request it opened, and what the
/// keeper's status says of the room.
struct First {
    status: Status,
    body: String,
    room: Option<String>,
    asked: usize,
}

async fn first_tick_of(record: &Snapshot, inputs: Inputs, room: Roomy) -> First {
    assert!(tenir_charter::build::empty(record.platforms.get(&lab())));
    let dir = TempDir::new().unwrap();
    let keeper = keeper(host(&dir, record)).with(tenir_keeper::NoEngine, room, inputs);
    let status = keeper.tick().await;
    let Status::Opened { change, .. } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(pulls(&dir), 1);
    let pull: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("pulls").join(format!("{change}.json"))).unwrap(),
    )
    .unwrap();
    First {
        body: pull["body"].as_str().unwrap().to_owned(),
        room: keeper.room_said(),
        asked: keeper
            .checker
            .asked
            .load(std::sync::atomic::Ordering::SeqCst),
        status,
    }
}

async fn first_tick(room: Option<tenir_keeper::checks::platform::Room>) -> First {
    first_tick_of(
        &before_the_build(),
        inputs(),
        Roomy {
            room: room.into(),
            ..Roomy::default()
        },
    )
    .await
}

/// What the build's change says of the room, after its first paragraph.
fn room_paragraph(body: &str) -> Option<&str> {
    let (_, after) = body.split_once("## Room\n\n")?;
    Some(after.split_once("\n\n").map_or(after, |(room, _)| room))
}

const GOES_ON: &str = "The build goes on all the same: a cluster may add nodes on demand, and this count cannot know that every pod fits one node. A step whose pods cannot be scheduled says so, with the scheduler's words and the nodes' room.";

/// Room is said, and is no gate: on a cluster that
/// seems too small, the build opens, and its change and the keeper's
/// status carry the count.
#[tokio::test]
async fn a_build_opens_on_a_cluster_that_seems_too_small_and_its_change_carries_the_count() {
    // 3 CPU free: Agent Substrate's 2310m fits, its worker pool does not.
    let first = first_tick(Some(nodes(&[("kind-control-plane", 3000, 12 << 10)]))).await;
    let Status::Opened { title, .. } = &first.status else {
        panic!("{:?}", first.status);
    };
    assert!(title.starts_with("Build the platform on lab"), "{title}");
    let words = format!(
        "The cluster seems to lack the room for what this build installs: \
         only 3 CPU and 12.0 GiB are free, the platform needs 29180m CPU and 49.8 GiB besides \
         tenir, which is there already: 2310m CPU and 1.8 GiB for agent-substrate, 26250m CPU \
         and 47.25 GiB for the worker pool, 21 workers of 1250m CPU and 2.25 GiB, as the plan \
         sizes it, 220m CPU and 320 MiB for the door, 2 pods of 110m and 160Mi, 200m CPU and \
         256 MiB for the session driver of team claims, 2 pods of 100m and 128Mi, and 200m CPU \
         and 256 MiB for the session driver of team growth, 2 pods of 100m and 128Mi. \
         The pod it installs that asks the most CPU is agent-substrate's pod postgres, 2010m CPU \
         and 1.0 GiB, and the one that asks the most memory one worker of the pool, 1250m CPU \
         and 2.25 GiB; the freest node, kind-control-plane, has 3 CPU and 12.0 GiB free. {GOES_ON}"
    );
    assert_eq!(
        room_paragraph(&first.body),
        Some(words.as_str()),
        "{}",
        first.body
    );
    assert_eq!(first.room.as_deref(), Some(words.as_str()));
}

/// The sum fits, and one worker fits no node, nor the database: said, with
/// the freest node.
#[tokio::test]
async fn a_worker_that_fits_no_node_is_said_though_the_sum_fits() {
    let many: Vec<(String, u128, u128)> = (0..40)
        .map(|i| (format!("node-{i:02}"), 1000, 4 << 10))
        .collect();
    let many: Vec<(&str, u128, u128)> = many.iter().map(|(n, c, m)| (n.as_str(), *c, *m)).collect();
    let first = first_tick(Some(nodes(&many))).await;
    let words = room_paragraph(&first.body).expect("the room is said");
    assert!(
        words.starts_with(
            "The cluster seems to lack the room for what this build installs: 40 CPU and 160.0 GiB are free, the platform needs 29180m CPU and 49.8 GiB"
        ),
        "{words}"
    );
    assert!(
        words.ends_with(&format!(
            "the one that asks the most memory one worker of the pool, 1250m CPU and 2.25 GiB. Of the pods it installs, agent-substrate's pod postgres and one worker of the pool fit no node: the freest, node-39, has 1 CPU and 4.0 GiB free. {GOES_ON}"
        )),
        "{words}"
    );
}

/// The sum fits, and a worker fits a node, but Agent Substrate's database,
/// the largest pod the build installs, fits none:
/// said, by its name.
#[tokio::test]
async fn a_database_that_fits_no_node_is_said_though_a_worker_fits() {
    let many: Vec<(String, u128, u128)> = (0..40)
        .map(|i| (format!("node-{i:02}"), 1500, 4 << 10))
        .collect();
    let many: Vec<(&str, u128, u128)> = many.iter().map(|(n, c, m)| (n.as_str(), *c, *m)).collect();
    let first = first_tick(Some(nodes(&many))).await;
    let words = room_paragraph(&first.body).expect("the room is said");
    assert!(
        words.ends_with(&format!(
            "The pod it installs that asks the most CPU is agent-substrate's pod postgres, 2010m CPU and 1.0 GiB, and the one that asks the most memory one worker of the pool, 1250m CPU and 2.25 GiB. Of the pods it installs, agent-substrate's pod postgres fits no node: the freest, node-39, has 1500m CPU and 4.0 GiB free. {GOES_ON}"
        )),
        "{words}"
    );
    assert_eq!(first.room.as_deref(), Some(words));
}

/// With room, and when the room cannot be read, nothing is said of it, and
/// the change is the same, byte for byte.
#[tokio::test]
async fn nothing_is_said_of_room_when_there_is_room_or_when_it_cannot_be_read() {
    let roomy = first_tick(Some(nodes(&[("kind-control-plane", 40_000, 64 << 10)]))).await;
    let unread = first_tick(None).await;
    for first in [&roomy, &unread] {
        assert_eq!(room_paragraph(&first.body), None, "{}", first.body);
        assert_eq!(first.room, None);
        assert_eq!(first.asked, 1);
    }
    assert_eq!(roomy.body, unread.body);
    assert_eq!(roomy.status, unread.status);
}

/// The room's words do not outlive their build:
/// they are what the build's change said when it opened, the room is not
/// read again while that change waits, and they go when ops close the
/// change without a merge, whose entry never reaches the record.
#[tokio::test]
async fn the_room_said_lasts_while_the_build_s_change_is_open_and_goes_when_ops_close_it() {
    let record = before_the_build();
    let dir = TempDir::new().unwrap();
    // Nobody passes the build's gate: its change stays open.
    let keeper = keeper(host_gated(&dir, &record, Gate::Pending)).with(
        tenir_keeper::NoEngine,
        Roomy {
            room: Some(nodes(&[("kind-control-plane", 3000, 12 << 10)])).into(),
            ..Roomy::default()
        },
        inputs(),
    );
    let status = keeper.tick().await;
    let Status::Opened { change, .. } = status else {
        panic!("{status:?}");
    };
    let said = keeper.room_said().expect("the room is said");
    *keeper.checker.room.lock().unwrap() = Some(nodes(&[("kind-control-plane", 40_000, 64 << 10)]));
    for _ in 0..2 {
        let status = keeper.tick().await;
        assert!(matches!(status, Status::Waiting { .. }), "{status:?}");
        assert_eq!(
            keeper.room_said().as_ref(),
            Some(&said),
            "as its change says"
        );
    }
    assert_eq!(
        keeper
            .checker
            .asked
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "read once, as the build opened"
    );
    keeper
        .host
        .close(&tenir_githost::ChangeRef {
            number: change,
            branch: String::new(),
        })
        .unwrap();
    for _ in 0..2 {
        let status = keeper.tick().await;
        assert_eq!(keeper.room_said(), None, "closed: {status:?}");
    }
}

/// A platform of tasks alone: the room is not read, and its build's change
/// and the keeper's status are byte for byte what they are on a cluster
/// whose room cannot be read, which is what they were before.
#[tokio::test]
async fn a_tasks_only_build_s_change_and_status_are_as_before_whatever_the_room() {
    let (record, errors) = Snapshot::from_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/materialised"),
    )
    .expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    let record = before_the_build_of(&record);
    let tiny = first_tick_of(
        &record,
        inputs(),
        Roomy {
            room: Some(nodes(&[("kind-control-plane", 100, 128)])).into(),
            ..Roomy::default()
        },
    )
    .await;
    let unread = first_tick_of(&record, inputs(), Roomy::default()).await;
    assert_eq!(tiny.asked, 0, "the room is not read");
    assert_eq!(tiny.room, None);
    assert_eq!(room_paragraph(&tiny.body), None, "{}", tiny.body);
    assert_eq!(tiny.body, unread.body);
    assert_eq!(tiny.status, unread.status);
    let json = serde_json::to_string(&tiny.status).unwrap();
    assert!(!json.contains("room"), "{json}");
}

/// A step whose pods cannot be scheduled says so: the scheduler's words for
/// one such pod, with the nodes' room beside them. The
/// suite's case: the worker pool on one node of 4 CPUs.
#[tokio::test]
async fn a_step_whose_pods_fit_on_no_node_says_so_with_the_scheduler_s_words_and_the_room() {
    use tenir_keeper::execute::Checker;
    let record = fixture();
    let pool = record.platforms[&lab()]
        .components
        .iter()
        .find(|c| c.pack.as_str() == "worker-pool")
        .unwrap()
        .clone();
    let packs = packs();
    let pack = packs.get("worker-pool").unwrap();
    let step = &pack.steps.install[0];
    let door = Door::default();
    let checks = tenir_keeper::checks::platform::PlatformChecks::new(door.clone());
    assert_eq!(checks.held(&lab(), &pool, pack, step).await, None);
    let message = "0/1 nodes are available: 1 Insufficient cpu. preemption: 0/1 nodes are available: 1 No preemption victims found for incoming pod.";
    let waits = |name: &str| {
        serde_json::json!({
            "metadata": { "name": name },
            "status": { "phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "lastTransitionTime": "2026-12-11T09:00:00Z", "message": message,
            }] },
        })
    };
    door.seen.lock().unwrap().insert(
        "tenir-workers".into(),
        tenir_keeper::checks::waits::Seen {
            pods: serde_json::from_value(serde_json::json!([
                waits("workers-7c-a"),
                waits("workers-7c-b")
            ]))
            .unwrap(),
            ..Default::default()
        },
    );
    let found = checks
        .held(&lab(), &pool, pack, step)
        .await
        .expect("a pod waits for a node");
    assert_eq!(
        found.waiting.cure,
        tenir_keeper::checks::waits::Cure::Someone
    );
    assert_eq!(
        found.waiting.words(),
        "pod tenir-workers/workers-7c-a fits on no node, nor does 1 more of the namespace's pods, and the schedulable nodes have 3050m CPU and 8.0 GiB free in all, the freest, kind-control-plane, 3050m CPU and 8.0 GiB. The scheduler says: `0/1 nodes are available: 1 Insufficient cpu`"
    );
}

/// Argo CD has applied Argo CD's projects and applications of the build,
/// and nothing of a later wave yet.
struct AtWaveOne;

impl tenir_cluster::gitops::GitOpsEngine for AtWaveOne {
    async fn applied(
        &self,
        _: &tenir_cluster::gitops::AppRef,
        revision: &str,
    ) -> Result<tenir_cluster::gitops::Applied, tenir_cluster::Error> {
        Ok(tenir_cluster::gitops::Applied {
            revision: Some(revision.to_owned()),
            synced: false,
            healthy: false,
            message: Some("waiting for the sync".into()),
        })
    }

    async fn objects_applied(
        &self,
        _: &tenir_cluster::gitops::AppRef,
        _: &str,
        objects: &[tenir_cluster::gitops::ObjectRef],
    ) -> Result<tenir_cluster::gitops::ObjectsApplied, tenir_cluster::Error> {
        Ok(tenir_cluster::gitops::ObjectsApplied {
            applied_now: objects
                .iter()
                .filter(|o| o.kind == "AppProject" || o.kind == "Application")
                .cloned()
                .collect(),
            ..tenir_cluster::gitops::ObjectsApplied::default()
        })
    }
}

const UNSCHEDULED: &str = "pod tenir-workers/waits-a fits on no node. The scheduler says: `0/1 nodes are available: 1 Insufficient cpu`";

/// Passes every check, and says that a pod of each step waits for a node.
#[derive(Default)]
struct Waits {
    asked: std::sync::atomic::AtomicUsize,
}

impl tenir_keeper::execute::Checker for Waits {
    async fn check(
        &self,
        _: &Name,
        _: &tenir_record::platform::Component,
        _: &tenir_packs::model::Pack,
        _: &tenir_packs::model::Step,
    ) -> Vec<tenir_record::changelog::CheckRecord> {
        Vec::new()
    }

    async fn held(
        &self,
        _: &Name,
        _: &tenir_record::platform::Component,
        _: &tenir_packs::model::Pack,
        _: &tenir_packs::model::Step,
    ) -> Option<tenir_keeper::checks::waits::StepWait> {
        use tenir_keeper::checks::waits::{Cause, Cure, StepWait, Waiting};
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(StepWait::of(
            Waiting {
                namespace: "tenir-workers".into(),
                cause: Cause::Room,
                cure: Cure::Someone,
                short: "pod tenir-workers/waits-a fits on no node".into(),
                what: "pod tenir-workers/waits-a fits on no node".into(),
                said: Some((
                    "The scheduler",
                    "0/1 nodes are available: 1 Insufficient cpu".into(),
                )),
            },
            None,
        ))
    }
}

/// The first build of the fixture, its three agents accepted, on a cluster
/// where Argo CD stays at wave 1 and a pod of every step waits for a node:
/// the statuses of up to `limit` ticks, until the first that neither opens
/// nor merges, and the keeper's folder.
async fn a_build_whose_pods_wait(
    apply_within: std::time::Duration,
    limit: usize,
) -> (TempDir, Vec<Status>) {
    let record = before_the_build();
    let dir = TempDir::new().unwrap();
    let mut keeper = keeper(host(&dir, &record)).with(AtWaveOne, Waits::default(), inputs());
    keeper.apply_within = apply_within;
    let mut seen = Vec::new();
    for _ in 0..limit {
        let status = keeper.tick().await;
        let done = !matches!(status, Status::Opened { .. } | Status::Merged { .. });
        seen.push(status);
        if done && seen.len() > 1 {
            break;
        }
    }
    (dir, seen)
}

/// In a build that serves agents, a step that waits on its wave says which
/// of its pods waits for a node, through the tick: the status while it
/// applies.
#[tokio::test]
async fn an_agents_build_s_step_whose_pod_waits_says_so_while_it_applies() {
    let (_dir, seen) = a_build_whose_pods_wait(std::time::Duration::from_secs(3600), 6).await;
    let Some(Status::Applying { why, .. }) = seen.last() else {
        panic!("{seen:#?}");
    };
    assert!(
        why.contains(&format!(
            ": {UNSCHEDULED}. Give the cluster a node that takes the pod, or free room on the nodes it has: "
        )) && why.contains(" UTC Tenir undoes the build and asks ops what to do"),
        "{why}"
    );
}

/// The same, past the time a step has to be applied: the failed step's
/// evidence names the pod that waits, in the change that undoes the build.
#[tokio::test]
async fn an_agents_build_s_step_whose_pod_waits_names_it_in_its_failure() {
    let (dir, seen) = a_build_whose_pods_wait(std::time::Duration::ZERO, 6).await;
    let pulls: Vec<String> = std::fs::read_dir(dir.path().join("pulls"))
        .unwrap()
        .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
        .collect();
    assert!(
        pulls.iter().any(|p| p.contains(UNSCHEDULED)
            && p.contains("what it applied was not ready within 0m of ")),
        "{seen:#?}"
    );
}

/// One agent's wait is its own: an agent seen served
/// stays served when another agent's placement moves the routes' version,
/// and the keeper's status names the agent that really waits.
#[tokio::test]
async fn a_second_agent_placed_leaves_the_first_served_and_the_status_names_the_one_that_waits() {
    let record = placed(&["claims/intake", "growth/notes"]);
    let version = routes(&record);
    let door = Door::default();
    door.holding(&version, &version);
    door.files_of(&record);
    let dir = TempDir::new().unwrap();
    let keeper = door_keeper(&dir, &record, &door);
    // The first tick places release-helper, and sees the other two served.
    let status = keeper.tick().await;
    let Status::Opened { change, title } = &status else {
        panic!("{status:?}");
    };
    assert!(title.contains("release-helper"), "{title}");
    let intake = WorkloadRef::parse("claims/intake").unwrap();
    let notes = WorkloadRef::parse("growth/notes").unwrap();
    let first = keeper.agents_said();
    let served = first[&intake].clone();
    assert!(seen_served(&served, &version), "{served}");
    assert!(seen_served(&first[&notes], &version), "{first:?}");
    keeper
        .host
        .merge(&tenir_githost::ChangeRef {
            number: *change,
            branch: String::new(),
        })
        .await
        .unwrap();
    // The routes move on for release-helper, and both door pods lag.
    let reads = door.reads.lock().unwrap().len();
    let status = keeper.tick().await;
    let Status::Materialising { workload, why } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(workload, "growth/release-helper");
    assert!(
        why.starts_with("it waits for the door to serve it: 2 of the 2 pods behind Service tenir-door/door-status's port 8090 do not hold the routes of the record's head")
            && why.ends_with("ConfigMap tenir-runs-growth/release-helper has no agent.yaml yet"),
        "{why}"
    );
    let said = keeper.agents_said();
    assert_eq!(said[&intake], served, "not set back to waiting");
    assert_eq!(said[&notes], first[&notes]);
    assert!(
        because(&keeper, "claims/intake").ends_with(&format!("placed on lab: {served}")),
        "{}",
        because(&keeper, "claims/intake")
    );
    // Neither served agent's ConfigMap is read again.
    let read: Vec<String> = door.reads.lock().unwrap()[reads..].to_vec();
    assert!(!read.iter().any(|n| n == "tenir-runs-claims"), "{read:?}");
}

/// Whether `said` is what the keeper says of an agent the door was seen to
/// serve, with the routes `version`, and a driver pass of 0 s (served
/// means seen served once).
fn seen_served(said: &str, version: &str) -> bool {
    said.strip_prefix("the door was seen to serve it at ")
        .and_then(|rest| rest.split_once(": "))
        .is_some_and(|(at, rest)| {
            Timestamp::parse(at).is_ok()
                && rest
                    == format!(
                        "every door pod held the routes of {version}, which carry it, and its team's session driver had had time to read its file (two passes, 0 s); it is not read again until the agent's placement changes, or the keeper restarts, when it is looked at again and waits two passes"
                    )
        })
}

/// The webhooks' addresses: every Secret's is `url`.
struct Hook(String);

impl tenir_keeper::notify::Webhooks for Hook {
    fn url<'a>(&'a self, _: &'a str) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async move { Some(self.0.clone()) })
    }
}

/// The fixture with its three agents placed, a door whose pods both lag,
/// and a charter whose ops have a webhook, which answers `answer`: a keeper
/// over it, the server, and the keeper's folder.
async fn told_ops(answer: u16) -> (TempDir, wiremock::MockServer, DoorKeeper) {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(answer))
        .mount(&server)
        .await;
    let charter = with_charter(&fixture(), |c| {
        format!("{c}notify:\n  ops: tenir-notify-ops\n")
    });
    let record = with(
        &charter,
        &build(
            &charter,
            &["claims/intake", "growth/notes", "growth/release-helper"],
        ),
    );
    let door = Door::default();
    door.holding("routes-before", "routes-before");
    door.files_of(&record);
    let dir = TempDir::new().unwrap();
    let keeper =
        door_keeper(&dir, &record, &door).with_notifier(Arc::new(tenir_keeper::notify::Notifier {
            webhooks: Box::new(Hook(server.uri())),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        }));
    (dir, server, keeper)
}

async fn posts(server: &wiremock::MockServer) -> usize {
    server.received_requests().await.unwrap_or_default().len()
}

/// A post to ops that goes out is made once for each late agent, however
/// many ticks it waits on.
#[tokio::test]
async fn a_post_to_ops_that_goes_out_is_made_once() {
    let (_dir, server, mut keeper) = told_ops(200).await;
    keeper.apply_within = std::time::Duration::ZERO;
    for _ in 0..4 {
        let status = keeper.tick().await;
        let Status::Materialising { why, .. } = &status else {
            panic!("{status:?}");
        };
        assert!(why.contains(", and ops are told: "), "{why}");
    }
    assert_eq!(posts(&server).await, 3, "one for each of the three agents");
}

/// A post to ops that fails is tried again at most once in the time a step
/// has to be applied, and the words say when it last failed.
#[tokio::test]
async fn a_failed_post_to_ops_is_tried_again_at_most_once_in_apply_within() {
    let (_dir, server, mut keeper) = told_ops(500).await;
    let within = std::time::Duration::from_secs(4);
    keeper.apply_within = within;
    // The wait begins: nothing is posted yet.
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Materialising { why, .. } if why.starts_with("it waits for the door to serve it: ")),
        "{status:?}"
    );
    assert_eq!(posts(&server).await, 0);
    tokio::time::sleep(within + std::time::Duration::from_millis(100)).await;
    // Late: one post for each agent, which fails.
    let started = std::time::Instant::now();
    let late = |status: &Status| {
        let Status::Materialising { why, .. } = status else {
            panic!("{status:?}");
        };
        assert!(
            why.contains(", and ops are not told: the post last failed at ")
                && why.contains(" (ops's webhook answered 500 Internal Server Error), and it is tried again 0m after that: "),
            "{why}"
        );
        why.clone()
    };
    let first = late(&keeper.tick().await);
    assert_eq!(posts(&server).await, 3);
    // Within `apply_within` of that, no tick posts again, and the words
    // still say when the post failed.
    let mut ticks = 0;
    while ticks == 0 || (ticks < 5 && started.elapsed() < std::time::Duration::from_secs(2)) {
        assert_eq!(late(&keeper.tick().await), first);
        ticks += 1;
    }
    assert_eq!(
        posts(&server).await,
        3,
        "not posted again over {ticks} ticks"
    );
    // Past it, it is tried again, once.
    tokio::time::sleep(within + std::time::Duration::from_millis(100)).await;
    let again = late(&keeper.tick().await);
    assert_ne!(again, first, "the new failure's time");
    assert_eq!(posts(&server).await, 6);
}

/// What this keeper saw is in memory: after a restart, a placed agent the
/// door was seen to serve is looked at again, and waits two of the driver's
/// passes.
#[tokio::test]
async fn after_a_restart_a_served_agent_is_looked_at_again_and_waits_two_passes() {
    let record = all_placed();
    let version = routes(&record);
    let door = Door::default();
    door.holding(&version, &version);
    door.files_of(&record);
    let dir = TempDir::new().unwrap();
    let keeper = door_keeper(&dir, &record, &door);
    assert!(matches!(keeper.tick().await, Status::Idle { .. }));
    let again = TempDir::new().unwrap();
    let mut restarted = door_keeper(&again, &record, &door);
    restarted.driver_pass = std::time::Duration::from_secs(3600);
    let status = restarted.tick().await;
    let Status::Materialising { workload, why } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(workload, "claims/intake");
    assert!(
        why.starts_with("it waits for the door to serve it: its team's session driver has not had time to read its file yet: "),
        "{why}"
    );
}

/// Each agent's wait runs from when it began: an
/// agent that waited since the first tick is late, and one placed later,
/// whose wait began at its placement, is not.
#[tokio::test]
async fn each_agent_s_wait_runs_from_when_it_began() {
    let record = placed(&["claims/intake", "growth/notes"]);
    let version = routes(&record);
    let door = Door::default();
    door.holding(&version, &version);
    door.files_of(&record);
    door.files
        .lock()
        .unwrap()
        .remove(&("tenir-runs-growth".to_owned(), "notes".to_owned()));
    let dir = TempDir::new().unwrap();
    let mut keeper = door_keeper(&dir, &record, &door);
    let within = std::time::Duration::from_secs(2);
    keeper.apply_within = within;
    // The first tick places release-helper; notes waits from now.
    let status = keeper.tick().await;
    let Status::Opened { change, title } = &status else {
        panic!("{status:?}");
    };
    assert!(title.contains("release-helper"), "{title}");
    let notes = WorkloadRef::parse("growth/notes").unwrap();
    assert!(
        keeper.agents_said()[&notes].starts_with("it waits for the door to serve it: "),
        "{:?}",
        keeper.agents_said()
    );
    tokio::time::sleep(within + std::time::Duration::from_millis(100)).await;
    keeper
        .host
        .merge(&tenir_githost::ChangeRef {
            number: *change,
            branch: String::new(),
        })
        .await
        .unwrap();
    let status = keeper.tick().await;
    let Status::Materialising { workload, why } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(workload, "growth/notes");
    assert!(
        why.starts_with("the door did not serve it within 0m of "),
        "{why}"
    );
    let said = keeper.agents_said();
    assert!(
        said[&WorkloadRef::parse("growth/release-helper").unwrap()]
            .starts_with("it waits for the door to serve it: "),
        "{said:?}"
    );
}

/// An agent whose own placement changes is not served any more at its new
/// file: it is looked at again.
#[tokio::test]
async fn an_agent_whose_placement_changes_is_looked_at_again() {
    let record = all_placed();
    let version = routes(&record);
    let door = Door::default();
    door.holding(&version, &version);
    door.files_of(&record);
    let dir = TempDir::new().unwrap();
    let keeper = door_keeper(&dir, &record, &door);
    assert!(matches!(keeper.tick().await, Status::Idle { .. }));
    let intake = workload("claims/intake");
    assert!(seen_served(&keeper.agents_said()[&intake], &version));
    // A person changes intake's placement on main.
    let mut platform = record.platforms[&lab()].clone();
    platform
        .agents
        .iter_mut()
        .find(|a| a.workload == intake)
        .unwrap()
        .serve
        .resume_within = Some(tenir_record::values::Duration::parse("6s").unwrap());
    let files =
        tenir_keeper::execute::platform_files(&record, &lab(), &packs(), &platform).unwrap();
    let changed = with(&record, &files);
    assert_ne!(agent_file(&changed, &intake), agent_file(&record, &intake));
    let change = keeper
        .host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "edit/intake".into(),
                title: "Change intake's placement".into(),
                body: String::new(),
                files,
            },
            "a-person",
        )
        .unwrap();
    keeper.host.merge(&change).await.unwrap();
    let reads = door.reads.lock().unwrap().len();
    let status = keeper.tick().await;
    assert!(!matches!(status, Status::Idle { .. }), "{status:?}");
    let read: Vec<String> = door.reads.lock().unwrap()[reads..].to_vec();
    assert!(read.iter().any(|n| n == "tenir-runs-claims"), "{read:?}");
    assert!(!seen_served(&keeper.agents_said()[&intake], &version));
}

/// The keeper's wait for the driver and the driver's own pass are one
/// number: `tenir session-driver --tick` defaults to the
/// same constant, and the keeper waits two passes, 60 s.
#[test]
fn the_keeper_s_driver_pass_is_the_driver_s_tick() {
    assert_eq!(
        tenir_keeper::served::DRIVER_PASS.as_secs(),
        tenir_packs::render::session_driver::PASS_SECONDS
    );
    assert_eq!(
        (tenir_keeper::served::DRIVER_PASS * tenir_keeper::served::DRIVER_WAIT).as_secs(),
        60
    );
}

/// The fixture with its three agents placed, release-helper listing a
/// second caller, `pod:helpdesk/bot`, in its file and in its entry: what
/// the tests of placing again change.
fn placed_with_two_callers() -> Snapshot {
    let record = edited(&fixture(), |t| {
        t.replace(
            "callers: [\"pod:helpdesk/web\"]",
            "callers: [\"pod:helpdesk/web\", \"pod:helpdesk/bot\"]",
        )
    });
    let all = build(
        &record,
        &["claims/intake", "growth/notes", "growth/release-helper"],
    );
    with(&record, &all)
}

/// The changes of a placed agent that are no new version,
/// each with the text that edits release-helper's file and what its
/// agent's file then holds and no longer holds.
type NoNewVersion = (&'static str, fn(&str) -> String, &'static str, &'static str);

const NO_NEW_VERSION: [NoNewVersion; 4] = [
    (
        "a dropped caller",
        |t| t.replace(", \"pod:helpdesk/bot\"", ""),
        "pod:helpdesk/web",
        "pod:helpdesk/bot",
    ),
    (
        "an added caller",
        |t| {
            t.replace(
                "\"pod:helpdesk/bot\"",
                "\"pod:helpdesk/bot\", \"pod:helpdesk/ops\"",
            )
        },
        "pod:helpdesk/ops",
        "",
    ),
    (
        "a narrowed reach",
        |t| t.replace("  hosts: [api.github.com]\n", ""),
        "api.openai.com",
        "api.github.com",
    ),
    (
        "a lowered atOnce",
        |t| t.replace("atOnce: 10", "atOnce: 4"),
        "atOnce: 4",
        "atOnce: 10",
    ),
];

/// The record of `host`'s main, or of `revision`.
fn at(host: &LocalHost, revision: &str) -> Snapshot {
    let (record, errors) = Snapshot::from_git(host.repository(), revision).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

/// A file that only lists its kept directories in another order is the file
/// as placed: no change is opened and the status says nothing of it.
#[tokio::test]
async fn an_order_of_kept_directories_is_no_change_of_a_placed_agent() {
    let two = edited(&fixture(), |t| {
        t.replace("files: [/data]", "files: [/data, /cache]")
    });
    let all = build(
        &two,
        &["claims/intake", "growth/notes", "growth/release-helper"],
    );
    let base = with(&two, &all);
    let record = edited(&base, |t| t.replace("[/data, /cache]", "[/cache, /data]"));
    let helper = workload("growth/release-helper");
    let placed = &record.platforms[&lab()].agents[2];
    assert!(agent_placed_as_accepted(
        placed,
        &record.workloads[&helper].workload
    ));
    assert!(!helper_says(&record).contains("no new version"));
    let dir = TempDir::new().unwrap();
    let door = Door::default();
    door.holding(&routes(&record), &routes(&record));
    door.files_of(&record);
    let keeper = door_keeper(&dir, &record, &door);
    let status = keeper.tick().await;
    assert!(matches!(status, Status::Idle { .. }), "{status:?}");
    let said = keeper
        .agents_said()
        .get(&helper)
        .cloned()
        .unwrap_or_default();
    assert!(!said.contains("no new version"), "{said}");
}

/// What the views say of release-helper.
fn helper_says(record: &Snapshot) -> String {
    tenir_keeper::state::workload_views(record, &lab(), &[], &[])
        .into_iter()
        .find(|v| v.workload == "growth/release-helper")
        .expect("release-helper has a view")
        .because
}

/// A dropped caller, an added caller, a narrowed reach and a lowered
/// `atOnce` of a placed agent each take effect: the keeper
/// places the agent again, in a change of its own that the gate lets merge
/// as it lets a placement of the class `workload-same-version`, and
/// whose files are exactly what a first placement of the file as it now is
/// renders: the agent's file, the door's routes and the namespaces its
/// network policy admits. Once merged, the agent is placed as accepted.
#[tokio::test]
async fn a_change_that_is_no_new_version_is_placed_again() {
    let base = placed_with_two_callers();
    let packs = packs();
    let helper = workload("growth/release-helper");
    for (what, edit, holds, gone) in NO_NEW_VERSION {
        let record = edited(&base, edit);
        let file = &record.workloads[&helper].workload;
        let placed = &record.platforms[&lab()].agents[2];
        assert!(placed.same_version(file), "{what}");
        // The status, before: what the change is and what holds meanwhile.
        let fields = placed.differs(file).join(", ");
        let mut words = format!(
            "its change of {fields} is no new version, so Tenir places it again; until that placement merges and the door serves it, the agent serves as it was placed before, with the callers, reach and atOnce placed then"
        );
        // A lowered atOnce says what it does to new sessions.
        if what == "a lowered atOnce" {
            words.push_str("; once it holds, every new session is refused, with 503, while 4 or more sessions run, until their count falls below 4, and nothing ends a session yet");
        }
        assert_eq!(agent_change(placed, file), words, "{what}");
        assert_eq!(
            helper_says(&record),
            format!(
                "accepted; changed since it was placed on lab: {words}; no check of it has passed yet"
            ),
            "{what}"
        );

        // The keeper's whole tick, its clean-up of leftover changes
        // included, with the door serving the placement as it was.
        let dir = TempDir::new().unwrap();
        let door = Door::default();
        door.holding(&routes(&record), &routes(&record));
        door.files_of(&record);
        let keeper = door_keeper(&dir, &record, &door);
        let host = &keeper.host;
        let status = keeper.tick().await;
        let Status::Opened {
            change: number,
            title,
        } = status
        else {
            panic!("{what}: {status:?}");
        };
        assert_eq!(title, "Place growth/release-helper again on lab", "{what}");
        assert_eq!(
            keeper.agents_said().get(&helper),
            Some(&format!("Tenir places it again in #{number}")),
            "{what}"
        );
        let change = host
            .change(&tenir_githost::ChangeRef {
                number,
                branch: String::new(),
            })
            .await
            .unwrap();
        assert!(
            change
                .change
                .branch
                .starts_with("tenir/place-again/growth/release-helper-"),
            "{}",
            change.change.branch
        );
        // The entry and every file the change touches are what a first
        // placement of the file as it is now renders, with the time it was
        // first placed. The components stay as planned: the plan sizes the
        // pool for what is placed, and moves it in a change of its own.
        let head = at(host, &change.head.0);
        let first = with(
            &record,
            &build(
                &record,
                &["claims/intake", "growth/notes", "growth/release-helper"],
            ),
        );
        assert_eq!(
            head.platforms[&lab()].agents,
            first.platforms[&lab()].agents,
            "{what}"
        );
        assert_eq!(
            head.platforms[&lab()].components,
            record.platforms[&lab()].components,
            "{what}"
        );
        for path in paths(host, number).await {
            if path != "platform/lab/platform.yaml" {
                assert!(head.files[&path] == first.files[&path], "{what}: {path}");
            }
        }
        assert_eq!(
            head.platforms[&lab()].agents[2].placed_at,
            Some(Timestamp::parse(PLACED_AT).unwrap()),
            "{what}"
        );
        let file_now = agent_file(&head, &helper);
        assert!(file_now.contains(holds), "{what}: {file_now}");
        if !gone.is_empty() {
            assert!(agent_file(&base, &helper).contains(gone), "{what}");
            assert!(!file_now.contains(gone), "{what}: {file_now}");
        }
        // What the change touches: the entry, the agent's file, and the
        // door's routes when what they carry changed: the team's budget of
        // requests, from `atOnce`. A caller in a namespace the door already
        // admits changes nothing of the door's: the session driver checks
        // callers on each request.
        let mut want = vec![
            "platform/lab/apps/growth/release-helper.yaml",
            "platform/lab/platform.yaml",
        ];
        if what == "a lowered atOnce" {
            want.push("platform/lab/system/door/config.yaml");
        }
        assert_eq!(paths(host, number).await, want, "{what}");

        // The gate, as `tenir verify` runs it on Tenir's change.
        let report = tenir_packs::gate::judge(
            host.repository(),
            &change.base.0,
            &change.head.0,
            tenir_packs::gate::Asked {
                actor: "tenir[bot]",
                pushers: Some(&["tenir[bot]".to_owned()]),
                approvals: &[],
                now: Timestamp::parse("2026-12-12T09:00:00Z").unwrap(),
            },
            &packs,
            &|_, _| Vec::new(),
        )
        .unwrap();
        assert!(report.passed, "{what}: {}", report.to_text());
        let replaced = report
            .verdicts
            .iter()
            .find(|v| {
                v.change
                    .starts_with("workload growth/release-helper replaced on lab")
            })
            .unwrap_or_else(|| panic!("{what}: {}", report.to_text()));
        assert_eq!(
            replaced.class,
            Some(tenir_record::ChangeClass::WorkloadSameVersion),
            "{what}"
        );

        // The keeper's next ticks: its clean-up leaves the change open, the
        // change merges once its gate has passed, the agent waits for the
        // door to serve the new placement, and then the keeper is idle and
        // nothing more opens. A lowered atOnce is followed by the worker
        // pool's own change, which the plan sizes for what is placed.
        let mut merged = false;
        let mut end = None;
        for _ in 0..6 {
            match keeper.tick().await {
                Status::Merged { change, .. } if !merged => {
                    assert_eq!(change, number, "{what}: the change the clean-up left open");
                    merged = true;
                }
                Status::Materialising { workload, why }
                    if merged
                        && workload == "growth/release-helper"
                        && why.starts_with("it waits for the door to serve it: ") =>
                {
                    let head = at(host, "main");
                    door.holding(&routes(&head), &routes(&head));
                    door.files_of(&head);
                }
                Status::Idle { .. } if merged => {
                    end = Some("idle".to_owned());
                    break;
                }
                Status::Opened { title, .. } if merged && !title.contains("release-helper") => {
                    end = Some(title);
                    break;
                }
                other => panic!("{what}: {other:?}"),
            }
        }
        if what == "a lowered atOnce" {
            assert_eq!(
                end.as_deref(),
                Some("Change tenir-workers's settings on lab"),
                "{what}"
            );
        } else {
            assert_eq!(end.as_deref(), Some("idle"), "{what}");
        }
        let merged = at(host, "main");
        assert!(
            agent_placed_as_accepted(
                &merged.platforms[&lab()].agents[2],
                &merged.workloads[&helper].workload
            ),
            "{what}"
        );
        assert_eq!(
            helper_says(&merged),
            format!(
                "accepted; placed on lab; {} 4be1a3c5d7e9",
                tenir_keeper::agent_proof::NOT_RUN_YET
            ),
            "{what}"
        );
    }
}

/// A host over `record` on which Tenir's changes wait for their gate until
/// the flag returned is set; a person's pass at once.
fn host_held(dir: &TempDir, record: &Snapshot) -> (LocalHost, Arc<std::sync::atomic::AtomicBool>) {
    let pass = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate = pass.clone();
    let files: Files = record
        .files
        .iter()
        .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
        .collect();
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(move |input| {
            if input.actor == "tenir[bot]" && !gate.load(std::sync::atomic::Ordering::SeqCst) {
                Gate::Pending
            } else {
                Gate::Passed
            }
        }),
    )
    .unwrap();
    (host, pass)
}

/// The owner's change of release-helper's file, as `edit` makes it from
/// main, merges.
async fn owner_merges(host: &LocalHost, edit: fn(&str) -> String) {
    let path = "workloads/growth/release-helper/workload.yaml";
    let now = edited(&at(host, "main"), edit);
    owner_changes(
        host,
        Files::from([(path.to_owned(), Some(now.files[path].clone()))]),
    )
    .await;
}

/// The owner's change of `files` merges.
async fn owner_changes(host: &LocalHost, files: Files) {
    let owners = host
        .open_change_as(
            tenir_githost::NewChange {
                branch: format!("owner/release-helper-{}", owner_branch(host).await),
                title: "Change release-helper".into(),
                body: String::new(),
                files,
            },
            "alice",
        )
        .unwrap();
    host.merge(&owners).await.unwrap();
}

/// How many pull requests are open, and their numbers.
async fn open_numbers(host: &LocalHost) -> Vec<u64> {
    host.all_open_changes()
        .await
        .unwrap()
        .iter()
        .map(|c| c.change.number)
        .collect()
}

/// A name for the owner's next branch.
async fn owner_branch(host: &LocalHost) -> String {
    let head = host.head().await.unwrap().0;
    head[..12].to_owned()
}

/// What Tenir said on `number` when it closed it, if it did.
async fn closed_saying(host: &LocalHost, number: u64) -> Option<String> {
    host.comments(&tenir_githost::ChangeRef {
        number,
        branch: String::new(),
    })
    .await
    .unwrap()
    .into_iter()
    .map(|c| c.body)
    .find(|b| b.starts_with(tenir_keeper::branch::CLOSED_BY_TENIR))
}

/// The keeper's clean-up of its leftover changes reads a placement again
/// for the agent it places, which the record holds: over several ticks,
/// while its gate waits, the change stays open, nothing else opens, and the
/// status names it. Before, the clean-up read its branch as a workload
/// named after the agent, its image and "again", which the record does not
/// hold, closed it, and the next tick opened it again (suite run
/// 49035508227).
#[tokio::test]
async fn the_clean_up_of_leftover_changes_leaves_an_open_placement_again_open() {
    let record = placed_with_two_callers();
    let dir = TempDir::new().unwrap();
    let (host, _) = host_held(&dir, &record);
    let keeper = keeper(host);
    owner_merges(&keeper.host, NO_NEW_VERSION[0].1).await;
    let status = keeper.tick().await;
    let Status::Opened { change, title } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(title, "Place growth/release-helper again on lab");
    for _ in 0..3 {
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::Opened { .. } | Status::Failed { .. }),
            "{status:?}"
        );
        assert_eq!(open_numbers(&keeper.host).await, [*change]);
        assert_eq!(closed_saying(&keeper.host, *change).await, None);
        assert_eq!(
            keeper.agents_said()[&workload("growth/release-helper")],
            format!("Tenir places it again in #{change}")
        );
    }
}

/// A placement again that is open for another change stays open, and is the
/// only one, when the owner then only lists `keep.files` or `tenantsFrom`
/// in another order: the branch's hash does not depend on that order.
#[tokio::test]
async fn an_open_placement_again_stays_open_after_a_reorder_only_edit() {
    let two = edited(&fixture(), |t| {
        t.replace("files: [/data]", "files: [/data, /cache]")
    });
    let all = build(
        &two,
        &["claims/intake", "growth/notes", "growth/release-helper"],
    );
    let record = with(&two, &all);
    let dir = TempDir::new().unwrap();
    let (host, _) = host_held(&dir, &record);
    let keeper = keeper(host);
    owner_merges(&keeper.host, |t| t.replace("atOnce: 10", "atOnce: 4")).await;
    let Status::Opened { change, .. } = keeper.tick().await else {
        panic!("the change was to open");
    };
    owner_merges(&keeper.host, |t| {
        t.replace("[/data, /cache]", "[/cache, /data]")
    })
    .await;
    for _ in 0..2 {
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::Opened { .. } | Status::Failed { .. }),
            "{status:?}"
        );
        assert_eq!(open_numbers(&keeper.host).await, [change]);
        assert_eq!(closed_saying(&keeper.host, change).await, None);
    }
}

/// The clean-up still withdraws a placement again whose agent the record
/// no longer holds, as it withdraws a first placement's, and says why.
#[tokio::test]
async fn the_clean_up_of_leftover_changes_closes_a_placement_again_whose_agent_is_gone() {
    let record = placed_with_two_callers();
    let dir = TempDir::new().unwrap();
    let (host, _) = host_held(&dir, &record);
    let keeper = keeper(host);
    owner_merges(&keeper.host, NO_NEW_VERSION[0].1).await;
    let Status::Opened { change, .. } = keeper.tick().await else {
        panic!("the change was to open");
    };
    // The owner takes the agent's files out of the record.
    let gone: Files = record
        .files
        .keys()
        .filter(|p| p.starts_with("workloads/growth/release-helper/"))
        .map(|p| (p.clone(), None))
        .collect();
    owner_changes(&keeper.host, gone).await;
    let status = keeper.tick().await;
    assert!(!matches!(status, Status::Opened { .. }), "{status:?}");
    assert!(open_numbers(&keeper.host).await.is_empty());
    let said = closed_saying(&keeper.host, change)
        .await
        .unwrap_or_default();
    assert!(
        said.contains("It is about growth/release-helper, which the record no longer holds."),
        "{said}"
    );
}

/// Changed again while open: the owner changes the agent's
/// file again while Tenir's change that places it again waits for its
/// gate. The keeper's clean-up of its leftover changes closes that change,
/// which would place a file that is no longer the accepted one, and says
/// why on it, as it closes any change of its own that the record no longer
/// leads to; the same tick opens one for the file as it is now. One change
/// is open at the end, the status names it, the closed one is nobody's
/// decline, and merged, the open one places the file as it is now: the
/// first change's dropped caller stays dropped, and the second's added
/// caller is listed.
#[tokio::test]
async fn changed_again_while_open() {
    let record = placed_with_two_callers();
    let dir = TempDir::new().unwrap();
    let (host, pass) = host_held(&dir, &record);
    let keeper = keeper(host);
    let helper = workload("growth/release-helper");

    // The owner drops a caller; Tenir places it again.
    owner_merges(&keeper.host, NO_NEW_VERSION[0].1).await;
    let Status::Opened { change: first, .. } = keeper.tick().await else {
        panic!("the first change was to open");
    };
    // While it waits for its gate, the owner adds a caller.
    owner_merges(&keeper.host, |t| {
        t.replace(
            "\"pod:helpdesk/web\"",
            "\"pod:helpdesk/web\", \"pod:helpdesk/ops\"",
        )
    })
    .await;
    let status = keeper.tick().await;
    let Status::Opened {
        change: second,
        title,
    } = &status
    else {
        panic!("{status:?}");
    };
    assert_ne!(*second, first);
    assert_eq!(title, "Place growth/release-helper again on lab");
    assert_eq!(
        open_numbers(&keeper.host).await,
        [*second],
        "one open change"
    );
    let said = closed_saying(&keeper.host, first).await.unwrap_or_default();
    assert!(
        said.contains("It places growth/release-helper again as its file was when it opened, and the file changed since."),
        "{said}"
    );
    assert_eq!(
        keeper.agents_said()[&helper],
        format!("Tenir places it again in #{second}")
    );
    assert!(
        keeper.closed.lines().is_empty(),
        "{:?}",
        keeper.closed.lines()
    );
    // A tick more opens nothing and says the same.
    let status = keeper.tick().await;
    assert!(!matches!(status, Status::Opened { .. }), "{status:?}");
    assert_eq!(open_numbers(&keeper.host).await, [*second]);
    assert_eq!(
        keeper.agents_said()[&helper],
        format!("Tenir places it again in #{second}")
    );

    // Its gate passes and the keeper merges it: the agent is placed as its
    // file is now, and nothing more opens.
    pass.store(true, std::sync::atomic::Ordering::SeqCst);
    let status = keeper.tick().await;
    assert!(
        matches!(status, Status::Merged { change, .. } if change == *second),
        "{status:?}"
    );
    let main = at(&keeper.host, "main");
    let entry = &main.platforms[&lab()].agents[2];
    assert!(
        agent_placed_as_accepted(entry, &main.workloads[&helper].workload),
        "{entry:?}"
    );
    let callers: Vec<String> = entry
        .serve
        .callers
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        callers.contains(&"pod:helpdesk/ops".to_owned()),
        "{callers:?}"
    );
    assert!(
        !callers.contains(&"pod:helpdesk/bot".to_owned()),
        "{callers:?}"
    );
    let status = keeper.tick().await;
    assert!(!matches!(status, Status::Opened { .. }), "{status:?}");
    assert!(open_numbers(&keeper.host).await.is_empty());
}

/// An added caller in a namespace the door did not admit before: the
/// charter lets the team name callers from it, the owner lists
/// one, and Tenir places the agent again with the door's network policy,
/// which now admits that namespace, in the same change. The gate lets it
/// merge as a placement of the class `workload-same-version`.
#[tokio::test]
async fn an_added_caller_in_a_namespace_the_door_did_not_admit_comes_with_the_door_s_policy() {
    let base = with_charter(&placed_with_two_callers(), |t| {
        t.replace(
            "  growth:\n    namespaces: [helpdesk]",
            "  growth:\n    namespaces: [helpdesk, billing]",
        )
    });
    let record = edited(&base, |t| {
        t.replace(
            "\"pod:helpdesk/bot\"",
            "\"pod:helpdesk/bot\", \"pod:billing/invoices\"",
        )
    });
    let policy = "platform/lab/system/door/network-policy.yaml";
    let admits = "kubernetes.io/metadata.name: billing";
    let before = String::from_utf8(record.files[policy].clone()).unwrap();
    assert!(!before.contains(admits), "{before}");

    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let (number, title) = opened(next(&host, &record).await);
    assert_eq!(title, "Place growth/release-helper again on lab");
    assert_eq!(
        paths(&host, number).await,
        [
            "platform/lab/apps/growth/release-helper.yaml",
            "platform/lab/platform.yaml",
            policy,
        ]
    );
    let change = host
        .change(&tenir_githost::ChangeRef {
            number,
            branch: String::new(),
        })
        .await
        .unwrap();
    let head = at(&host, &change.head.0);
    let after = String::from_utf8(head.files[policy].clone()).unwrap();
    assert!(after.contains(admits), "{after}");
    // What a first placement of the file as it is now renders.
    let first = with(
        &record,
        &build(
            &record,
            &["claims/intake", "growth/notes", "growth/release-helper"],
        ),
    );
    assert!(head.files[policy] == first.files[policy]);
    assert!(agent_file(&head, &workload("growth/release-helper")).contains("pod:billing/invoices"));
    let report = tenir_packs::gate::judge(
        host.repository(),
        &change.base.0,
        &change.head.0,
        tenir_packs::gate::Asked {
            actor: "tenir[bot]",
            pushers: Some(&["tenir[bot]".to_owned()]),
            approvals: &[],
            now: Timestamp::parse("2026-12-12T09:00:00Z").unwrap(),
        },
        &packs(),
        &|_, _| Vec::new(),
    )
    .unwrap();
    assert!(report.passed, "{}", report.to_text());
}

/// A change placed again that a person closed is said, with the pull
/// request to reopen, and nothing else opens for it; a later change of the
/// file is a change of its own.
#[tokio::test]
async fn a_placement_again_that_a_person_closed_is_said_and_a_later_change_opens_its_own() {
    let base = placed_with_two_callers();
    let record = edited(&base, NO_NEW_VERSION[0].1);
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let (number, _) = opened(next(&host, &record).await);
    let (status, said) = next_said(&host, &record).await;
    assert!(status.is_none(), "{status:?}");
    assert_eq!(
        said[&workload("growth/release-helper")],
        format!("Tenir places it again in #{number}")
    );
    host.close(&tenir_githost::ChangeRef {
        number,
        branch: String::new(),
    })
    .unwrap();
    let (status, said) = next_said(&host, &record).await;
    assert!(status.is_none(), "{status:?}");
    assert_eq!(
        said[&workload("growth/release-helper")],
        format!(
            "#{number}, which places it again on lab, was closed without a merge; to let Tenir go on, change the agent's file again, and Tenir places it again in a change of its own, or reopen #{number}, which was made on main as it was then and may no longer merge"
        )
    );
    // The owner changes the file again, and it merges: its own change
    // opens.
    let later = edited(&record, NO_NEW_VERSION[3].1);
    let path = "workloads/growth/release-helper/workload.yaml";
    let owners = host
        .open_change_as(
            tenir_githost::NewChange {
                branch: "owner/release-helper".into(),
                title: "Change release-helper".into(),
                body: String::new(),
                files: Files::from([(path.to_owned(), Some(later.files[path].clone()))]),
            },
            "alice",
        )
        .unwrap();
    host.merge(&owners).await.unwrap();
    let later = at(&host, "main");
    let (again, title) = opened(next(&host, &later).await);
    assert_ne!(again, number);
    assert_eq!(title, "Place growth/release-helper again on lab");
}

/// A new version placed by hand over the version that serves, in its
/// place, is refused by the gate though the entry is the accepted file:
/// its sessions run on that version. The keeper places it beside instead.
/// A new image is one; so is a changed model, since another credential can
/// set another variable in the actor template.
#[tokio::test]
async fn a_new_version_swapped_in_place_by_hand_is_refused_by_the_gate() {
    type Case = (fn(&str) -> String, &'static str, &'static str);
    let cases: [Case; 2] = [
        (
            |t| {
                t.replace("@sha256:4be1", "@sha256:5be1")
                    .replace(", \"pod:helpdesk/bot\"", "")
            },
            "image",
            "",
        ),
        (
            |t| t.replace("  model: growth-openai\n", ""),
            "reach.model",
            "",
        ),
    ];
    for (edit, field, _) in cases {
        let base = placed_with_two_callers();
        let record = edited(&base, edit);
        let helper = workload("growth/release-helper");
        let dir = TempDir::new().unwrap();
        let host = host(&dir, &record);
        // The keeper places it beside the version that serves.
        let (_, title) = opened(next(&host, &record).await);
        assert_eq!(
            title,
            tenir_keeper::materialise::beside_title(&helper, &lab()),
            "{field}"
        );
        // A person does it by hand, as Tenir would.
        let mut platform = record.platforms[&lab()].clone();
        platform.agents[2] = PlacedAgent::of(
            &helper,
            &record.workloads[&helper].workload,
            Some(Timestamp::parse(PLACED_AT).unwrap()),
        )
        .unwrap();
        let files =
            tenir_keeper::execute::platform_files(&record, &lab(), &packs(), &platform).unwrap();
        let change = host
            .open_change_as(
                tenir_githost::NewChange {
                    branch: "by-hand/release-helper".into(),
                    title: "Place growth/release-helper again".into(),
                    body: String::new(),
                    files,
                },
                "tenir[bot]",
            )
            .unwrap();
        let status = host.change(&change).await.unwrap();
        let report = tenir_packs::gate::judge(
            host.repository(),
            &status.base.0,
            &status.head.0,
            tenir_packs::gate::Asked {
                actor: "tenir[bot]",
                pushers: Some(&["tenir[bot]".to_owned()]),
                approvals: &["avery".to_owned()],
                now: Timestamp::parse("2026-12-12T09:00:00Z").unwrap(),
            },
            &packs(),
            &|_, _| Vec::new(),
        )
        .unwrap();
        assert!(!report.passed, "{field}: {}", report.to_text());
        let refusal = format!(
            "places growth/release-helper again with another {field} than it was placed with, which is a new version: a new version is placed beside the one that serves, as its next version, and serves new sessions once its trial passes and, when the agent has scenarios, once they kept it"
        );
        assert!(
            report.errors.iter().any(|e| e.message == refusal),
            "{field}: {}",
            report.to_text()
        );
    }
}

/// "Placed once the door serves it" holds for an agent placed again: its
/// file changes, so the keeper is not idle and its status says it waits
/// for the door until its team's driver has had its two passes with the new
/// file and, when the door's routes moved with it (a shorter answer time),
/// every door pod holds them; then it says placed. The other agents stay
/// served. (A lowered `atOnce` moves the routes too, and then the plan
/// shrinks the pool in a change of its own.)
#[tokio::test]
async fn an_agent_placed_again_waits_for_the_door_again_and_then_says_placed() {
    let shorter: fn(&str) -> String = |t| t.replace("answerWithin: 2m", "answerWithin: 1m");
    for (what, edit) in [
        (NO_NEW_VERSION[0].0, NO_NEW_VERSION[0].1),
        ("a shorter answer time", shorter),
    ] {
        let record = placed_with_two_callers();
        let before = routes(&record);
        let door = Door::default();
        door.holding(&before, &before);
        door.files_of(&record);
        let dir = TempDir::new().unwrap();
        let keeper = door_keeper(&dir, &record, &door);
        assert!(matches!(keeper.tick().await, Status::Idle { .. }), "{what}");
        let helper = workload("growth/release-helper");
        let intake = workload("claims/intake");
        let served = keeper.agents_said()[&intake].clone();
        assert!(seen_served(&served, &before), "{what}: {served}");

        // The owner's change merges.
        let changed = edited(&record, edit);
        let path = "workloads/growth/release-helper/workload.yaml";
        let owners = keeper
            .host
            .open_change_as(
                tenir_githost::NewChange {
                    branch: "owner/release-helper".into(),
                    title: format!("release-helper: {what}"),
                    body: String::new(),
                    files: Files::from([(path.to_owned(), Some(changed.files[path].clone()))]),
                },
                "alice",
            )
            .unwrap();
        keeper.host.merge(&owners).await.unwrap();
        let status = keeper.tick().await;
        let Status::Opened { change, title } = &status else {
            panic!("{what}: {status:?}");
        };
        assert_eq!(title, "Place growth/release-helper again on lab", "{what}");
        let says = because(&keeper, "growth/release-helper");
        assert!(
            says.starts_with("accepted; changed since it was placed on lab: its change of ")
                && says.ends_with(&format!(
                    " is no new version, so Tenir places it again; until that placement merges and the door serves it, the agent serves as it was placed before, with the callers, reach and atOnce placed then; no check of it has passed yet: Tenir places it again in #{change}"
                )),
            "{what}: {says}"
        );
        keeper
            .host
            .merge(&tenir_githost::ChangeRef {
                number: *change,
                branch: String::new(),
            })
            .await
            .unwrap();

        // Merged: what serves it lags, and it waits.
        let head = at(&keeper.host, "main");
        let after = routes(&head);
        assert_eq!(after != before, what == "a shorter answer time", "{what}");
        let status = keeper.tick().await;
        let Status::Materialising { workload, why } = &status else {
            panic!("{what}: {status:?}");
        };
        assert_eq!(workload, "growth/release-helper", "{what}");
        assert!(
            why.starts_with("it waits for the door to serve it: "),
            "{what}: {why}"
        );
        assert_eq!(
            why.contains("do not hold the routes of the record's head"),
            after != before,
            "{what}: {why}"
        );
        assert_eq!(
            because(&keeper, "growth/release-helper"),
            format!(
                "accepted; placed on lab; {} 4be1a3c5d7e9: {why}",
                tenir_keeper::agent_proof::NOT_RUN_YET
            ),
            "{what}"
        );
        assert_eq!(
            keeper.agents_said()[&intake],
            served,
            "{what}: not set back to waiting"
        );

        // The door's pods and the driver's ConfigMap hold the new placement.
        door.holding(&after, &after);
        door.files_of(&head);
        let status = keeper.tick().await;
        assert!(matches!(status, Status::Idle { .. }), "{what}: {status:?}");
        let said = &keeper.agents_said()[&helper];
        assert!(seen_served(said, &after), "{what}: {said}");
        assert_eq!(
            because(&keeper, "growth/release-helper"),
            format!(
                "accepted; placed on lab; {} 4be1a3c5d7e9: {said}",
                tenir_keeper::agent_proof::NOT_RUN_YET
            ),
            "{what}"
        );
    }
}

/// The digest the stand-in stage gives a declared agent's image.
const TRIED_DIGEST: &str =
    "sha256:6666666666666666666666666666666666666666666666666666666666666666";

/// A stage and an agent's trial that a test plays: every agent's image is
/// read as the notes sample's and staged into the charter's registry; the
/// trial's Job is not started until the keeper starts it, then runs until
/// the test says what it saw.
#[derive(Default)]
struct Tries {
    /// The Jobs the keeper started, with the draft each tries.
    started: std::sync::Mutex<Vec<(k8s_openapi::api::batch::v1::Job, String)>>,
    /// What the Job saw, once the test lets it end.
    seen: std::sync::Mutex<Option<tenir_keeper::agent_trial::Seen>>,
    /// Why the guard on the keeper's right is not on the cluster, when it
    /// is not.
    no_guard: std::sync::Mutex<Option<String>>,
    /// How many Jobs the keeper started in all.
    starts: std::sync::atomic::AtomicUsize,
    /// How many times the keeper asked for the guard.
    guards: std::sync::atomic::AtomicUsize,
    /// Why the cluster refuses the trial's Job, when it does.
    refuse_start: std::sync::Mutex<Option<String>>,
    /// The declarations whose trial Jobs the keeper ended at once.
    ended: std::sync::Mutex<Vec<u64>>,
    /// Whether a started Job's pod is held back, its container not started.
    pending: std::sync::atomic::AtomicBool,
    /// The proof Jobs the keeper started and that are on the cluster, each
    /// with its proof's key.
    proofs: std::sync::Mutex<Vec<(k8s_openapi::api::batch::v1::Job, String)>>,
    /// What a proof's Job saw, once the test lets it end.
    /// What a proof's Job of each agent saw, by the agent's name, once the
    /// test lets it end.
    proof_seen: std::sync::Mutex<BTreeMap<String, tenir_keeper::agent_proof::Seen>>,
    /// The most proof Jobs that ran at once.
    proofs_at_once: std::sync::atomic::AtomicUsize,
    /// Jobs labelled as proofs that the keeper did not start: the agent, the
    /// version, and whether they carry the proof's annotation.
    foreign: std::sync::Mutex<Vec<(String, String, bool)>>,
    /// Why the list of proof Jobs cannot be read, when it cannot.
    list_fails: std::sync::Mutex<Option<String>>,
    /// How many proof Jobs the keeper started in all.
    proof_starts: std::sync::atomic::AtomicUsize,
    /// Whether these trials run agents' proofs: off, as a keeper's trials
    /// that run none, unless a test turns it on.
    proving: std::sync::atomic::AtomicBool,
}

impl Trials for Tries {
    fn wrap<'a>(
        &'a self,
        _key: &'a str,
        _image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Wrap> + Send + 'a>> {
        Box::pin(async { Wrap::Failed("no wraps here".into()) })
    }

    fn clean_wrap<'a>(&'a self, _key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn advance<'a>(
        &'a self,
        declaration: &'a Declaration,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Progress> + Send + 'a>> {
        let name = declaration.workload.name.to_string();
        Box::pin(async move {
            let inspection = serde_json::from_value(serde_json::json!({
                "reference": format!("ghcr.io/acme/{name}:1.0"),
                "pinned": format!("ghcr.io/acme/{name}@{TRIED_DIGEST}"),
                "digest": TRIED_DIGEST, "os": "linux", "architecture": "arm64",
                "entrypoint": ["/notes"], "layers": 1, "size": 1,
                "exposedPorts": ["80/tcp"], "volumes": ["/data"],
                "healthCheck": true, "healthPath": "/healthz",
            }))
            .unwrap();
            Progress::Done(Box::new(tenir_keeper::draft::Found {
                inspection: Some(inspection),
                staged: Some(format!(
                    "ghcr.io/acme/agents/{name}:stage-6666@{TRIED_DIGEST}"
                )),
                ..Default::default()
            }))
        })
    }

    fn clean<'a>(
        &'a self,
        _declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn agent_trial<'a>(
        &'a self,
        _declaration: &'a Declaration,
        trial: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<tenir_keeper::trial::AgentRun>> + Send + 'a>> {
        use tenir_keeper::trial::AgentRun;
        Box::pin(async move {
            let started = self.started.lock().unwrap().iter().any(|(_, t)| t == trial);
            Some(match (started, self.seen.lock().unwrap().clone()) {
                (false, _) => AgentRun::NotStarted,
                (true, None) if self.pending.load(std::sync::atomic::Ordering::SeqCst) => {
                    AgentRun::Pending
                }
                (true, None) => AgentRun::Running,
                (true, Some(seen)) => AgentRun::Ended(Ok(seen)),
            })
        })
    }

    fn start_agent_trial<'a>(
        &'a self,
        job: &'a k8s_openapi::api::batch::v1::Job,
        trial: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        if let Some(why) = self.refuse_start.lock().unwrap().clone() {
            return Box::pin(async move { Err(why) });
        }
        self.started
            .lock()
            .unwrap()
            .push((job.clone(), trial.to_owned()));
        self.starts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn end_agent_trial<'a>(
        &'a self,
        _team: &'a Name,
        number: u64,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.ended.lock().unwrap().push(number);
        Box::pin(async {})
    }

    fn agent_trial_guard<'a>(
        &'a self,
        _team: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        self.guards
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let guard = self.no_guard.lock().unwrap().clone();
        Box::pin(async move { guard.map_or(Ok(()), Err) })
    }

    fn clean_agent_trial<'a>(
        &'a self,
        _declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.started.lock().unwrap().clear();
        Box::pin(async {})
    }

    fn runs_proofs(&self) -> bool {
        self.proving.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn agent_proof<'a>(
        &'a self,
        workload: &'a WorkloadRef,
        version: &'a Name,
        proof: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<tenir_keeper::trial::ProofRun>> + Send + 'a>> {
        use tenir_keeper::trial::ProofRun;
        Box::pin(async move {
            if !self.runs_proofs() {
                return None;
            }
            let mut proofs = self.proofs.lock().unwrap();
            // A Job of another proof of the same version is stale.
            proofs.retain(|(job, key)| {
                !(proof_of(job) == (workload.name.to_string(), version.to_string()) && key != proof)
            });
            let started = proofs.iter().any(|(_, k)| k == proof);
            Some(
                match (
                    started,
                    self.proof_seen
                        .lock()
                        .unwrap()
                        .get(workload.name.as_str())
                        .cloned(),
                ) {
                    (false, _) => ProofRun::NotStarted,
                    (true, None) => ProofRun::Running,
                    (true, Some(seen)) => ProofRun::Ended(Ok(seen)),
                },
            )
        })
    }

    fn running_proofs<'a>(&'a self, _teams: &'a [Name]) -> tenir_keeper::trial::RunningProofs<'a> {
        use tenir_keeper::trial::RunningProof;
        if let Some(why) = self.list_fails.lock().unwrap().clone() {
            return Box::pin(async move { Err(why) });
        }
        let seen = self.proof_seen.lock().unwrap().clone();
        let mut running: Vec<RunningProof> = self
            .proofs
            .lock()
            .unwrap()
            .iter()
            .filter(|(job, _)| !seen.contains_key(&proof_of(job).0))
            .map(|(job, key)| {
                let (agent, version) = proof_of(job);
                RunningProof {
                    workload: workload(&format!("growth/{agent}")),
                    version: Name::new(version).unwrap(),
                    proof: Some(key.clone()),
                }
            })
            .collect();
        running.extend(
            self.foreign
                .lock()
                .unwrap()
                .iter()
                .map(|(agent, version, annotated)| RunningProof {
                    workload: workload(&format!("growth/{agent}")),
                    version: Name::new(version.clone()).unwrap(),
                    proof: annotated.then(|| "someone's".to_owned()),
                }),
        );
        Box::pin(async move { Ok(running) })
    }

    fn start_agent_proof<'a>(
        &'a self,
        job: &'a k8s_openapi::api::batch::v1::Job,
        proof: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        let mut proofs = self.proofs.lock().unwrap();
        // The Jobs that have not ended, as the cluster would run them.
        let seen = self.proof_seen.lock().unwrap();
        let running = proofs
            .iter()
            .filter(|(j, _)| !seen.contains_key(&proof_of(j).0))
            .count();
        self.proofs_at_once
            .fetch_max(running + 1, std::sync::atomic::Ordering::SeqCst);
        drop(seen);
        proofs.push((job.clone(), proof.to_owned()));
        self.proof_starts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn clean_agent_proof<'a>(
        &'a self,
        workload: &'a WorkloadRef,
        version: &'a Name,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.proofs
            .lock()
            .unwrap()
            .retain(|(job, _)| proof_of(job) != (workload.name.to_string(), version.to_string()));
        self.foreign.lock().unwrap().retain(|(a, v, _)| {
            (a.as_str(), v.as_str()) != (workload.name.as_str(), version.as_str())
        });
        Box::pin(async {})
    }
}

/// The agent and the version a proof's Job proves, by its labels.
fn proof_of(job: &k8s_openapi::api::batch::v1::Job) -> (String, String) {
    let labels = job.metadata.labels.clone().unwrap_or_default();
    (
        labels.get("tenir.dev/agent").cloned().unwrap_or_default(),
        labels.get("tenir.dev/version").cloned().unwrap_or_default(),
    )
}

/// Lets the proof's Job of `agent` end with `seen`, or keeps it running.
fn prove_as(tries: &Tries, agent: &str, seen: Option<tenir_keeper::agent_proof::Seen>) {
    let mut all = tries.proof_seen.lock().unwrap();
    match seen {
        Some(seen) => {
            all.insert(agent.to_owned(), seen);
        }
        None => {
            all.remove(agent);
        }
    }
}

/// alice's declaration of `name` in growth, with its callers.
fn declared_agent(name: &str) -> tenir_githost::NewChange {
    declared_in("growth", name, "")
}

/// A declaration of `name` in `team`, with its callers and `more` lines.
fn declared_in(team: &str, name: &str, more: &str) -> tenir_githost::NewChange {
    tenir_githost::NewChange {
        branch: format!("declare/{team}/{name}"),
        title: format!("Declare {team}/{name}"),
        body: String::new(),
        files: [(
            format!("workloads/{team}/{name}/workload.yaml"),
            Some(
                format!(
                    "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: {team}\nimage: ghcr.io/acme/{name}:1.0\nserve:\n  callers: [\"pod:helpdesk/desk\"]\n{more}"
                )
                .into_bytes(),
            ),
        )]
        .into(),
    }
}

/// A keeper over `record` that runs agents' trials with `tries`, its
/// checks on `door`.
fn trial_keeper(dir: &TempDir, record: &Snapshot, door: &Door, tries: &Arc<Tries>) -> DoorKeeper {
    let mut checks = tenir_keeper::checks::platform::PlatformChecks::new(door.clone());
    checks.attempts = 1;
    checks.pause = std::time::Duration::ZERO;
    let host = host(dir, record);
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(lab(), host, source, packs())
        .with_trials(tries.clone())
        .with(tenir_keeper::NoEngine, checks, inputs());
    keeper.driver_pass = std::time::Duration::ZERO;
    keeper
}

/// Main as the keeper's host holds it now.
fn main_now(keeper: &DoorKeeper) -> Snapshot {
    let head = futures_lite_block(keeper.host.head());
    Snapshot::from_git(keeper.host.repository(), &head.0)
        .unwrap()
        .0
}

/// The trial's entries on main now.
fn trial_entries(keeper: &DoorKeeper) -> Vec<PlacedAgent> {
    main_now(keeper).platforms[&lab()]
        .agents
        .iter()
        .filter(|a| a.trial.is_some())
        .cloned()
        .collect()
}

/// The card on `change`, once there is one.
fn card_of(keeper: &DoorKeeper, change: &tenir_githost::ChangeRef) -> Option<String> {
    bodies(keeper, change)
        .into_iter()
        .find(|b| b.contains(tenir_keeper::draft::DRAFTED))
}

/// What a Job saw that started in `ms`, its ready path answering 200.
fn started_in(ms: u64) -> tenir_keeper::agent_trial::Seen {
    tenir_keeper::agent_trial::Seen {
        answers: vec![tenir_keeper::agent_trial::Answer {
            status: 200,
            after_ms: ms,
            sent_ms: 0,
            said: "ok".into(),
            door: None,
            class: tenir_keeper::agent_trial::classify(200, "ok", None, true),
        }],
        ended: Some(204),
        error: None,
        cut: false,
    }
}

/// Ticks `keeper` until `done` holds, at most `n` times, with the door
/// serving what main renders.
async fn tick_until(
    keeper: &DoorKeeper,
    door: &Door,
    n: usize,
    done: impl Fn(&DoorKeeper) -> bool,
) -> Vec<Status> {
    let mut seen = Vec::new();
    for _ in 0..n {
        let head = keeper.host.head().await.unwrap();
        let (main, _) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
        door.holding(&routes(&main), &routes(&main));
        door.files_of(&main);
        seen.push(keeper.tick().await);
        if done(keeper) {
            return seen;
        }
    }
    panic!("not done after {n} ticks: {seen:#?}");
}

/// Ticks `keeper` `n` times, with the door serving what main renders.
async fn ticks_for(keeper: &DoorKeeper, door: &Door, n: usize) -> Vec<Status> {
    let mut seen = Vec::new();
    for _ in 0..n {
        let main = main_now(keeper);
        door.holding(&routes(&main), &routes(&main));
        door.files_of(&main);
        seen.push(keeper.tick().await);
    }
    seen
}

fn bodies(keeper: &DoorKeeper, change: &tenir_githost::ChangeRef) -> Vec<String> {
    futures_lite_block(keeper.host.comments(change))
        .into_iter()
        .map(|c| c.body)
        .collect()
}

fn futures_lite_block<T>(f: impl Future<Output = Result<T, tenir_githost::Error>>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f)).unwrap()
}

/// A declared agent runs once before it is proposed where the trial needs
/// nothing a person must approve: Tenir places its draft version alone,
/// for a team that has an agent, at the charter's draft allocation; once
/// the door serves it, the trial's Job runs as the team's trial account
/// against the draft version's candidate route; the card carries the
/// measured start beside the size it ran at, and proposes `resumeWithin`
/// from it. Once the result is read, the draft version comes off again, and
/// nothing of the trial is left. An image whose cold start is too slow is
/// proposed all the same: its card says the start, that it may include the
/// image's pull, what it comes to at the declared CPU and what to do. An
/// image whose ready path does not answer 200 is not proposed: its owner
/// reads why, and its draft version comes off too.
#[tokio::test(flavor = "multi_thread")]
async fn a_declared_agent_runs_once_before_its_card_and_a_slow_one_is_proposed() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();

    // The draft version is placed for the trial, by Tenir alone, and run.
    let statuses = tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    assert!(
        statuses.iter().any(|s| matches!(s,
            Status::Opened { title, .. } if title == "Try growth/helper on lab")),
        "{statuses:#?}"
    );
    let entry = trial_entries(&keeper)
        .into_iter()
        .find(|a| a.workload == workload("growth/helper"))
        .expect("the trial's entry on main");
    assert_eq!(entry.trial, Some(helper.number));
    assert!(entry.serve.callers.is_empty());
    assert_eq!(entry.allocation.at_once, 1);
    assert_eq!(entry.allocation.cpu.as_str(), "1");
    assert_eq!(entry.allocation.memory.as_str(), "2Gi");
    let (job, _) = tries.started.lock().unwrap()[0].clone();
    let job = serde_json::to_value(&job).unwrap();
    assert_eq!(job["metadata"]["namespace"], "tenir-runs-growth");
    let pod = &job["spec"]["template"]["spec"];
    assert_eq!(pod["serviceAccountName"], "tenir-trial");
    let args: Vec<String> = serde_json::from_value(pod["containers"][0]["args"].clone()).unwrap();
    assert!(
        args.contains(
            &"https://agents.tenir-door.svc/growth/helper/_candidate/v66666666".to_owned()
        ),
        "{args:?}"
    );
    assert!(args.contains(&"/healthz".to_owned()), "{args:?}");
    assert!(
        card_of(&keeper, &helper).is_none(),
        "no card before the trial"
    );

    // It started in 1.4 s: the card says so, and the draft version comes
    // off once it is read.
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    let statuses = tick_until(&keeper, &door, 8, |k| {
        card_of(k, &helper).is_some() && trial_entries(k).is_empty()
    })
    .await;
    assert!(
        statuses.iter().any(|s| matches!(s,
            Status::Opened { title, .. } if title == "End the trial of growth/helper on lab")),
        "{statuses:#?}"
    );
    let card = card_of(&keeper, &helper).unwrap();
    assert!(card.contains("Trial run:       tried once"), "{card}");
    // The keeper keeps the Job's own line, which the card's start is from.
    assert!(
        keeper
            .trials_read()
            .iter()
            .any(|(n, seen)| *n == helper.number
                && tenir_keeper::agent_trial::measured_start(seen) == Some(1_400)),
        "{:?}",
        keeper.trials_read()
    );
    assert!(
        card.contains("at the draft allocation of 1 CPU and 2Gi"),
        "{card}"
    );
    assert!(card.contains("cold start 1.4 s, one sample"), "{card}");
    assert!(
        card.contains("CPU time and peak memory: not measured"),
        "{card}"
    );
    assert!(
        card.contains("once it is placed, its proof times a resume against it"),
        "{card}"
    );
    // The gate's dry run reads the declaration over main as it is.
    assert!(card.contains("Needs ops:       nothing"), "{card}");
    let draft = tenir_githost::drafted::Draft::read(&card).unwrap();
    let file =
        String::from_utf8(draft.files["workloads/growth/helper/workload.yaml"].clone()).unwrap();
    assert!(file.contains("resumeWithin:"), "{file}");
    assert!(file.contains("one trial run"), "{file}");
    // Nothing of the trial is left: no entry, no file under apps/, no Job.
    assert!(
        !main_now(&keeper)
            .files
            .keys()
            .any(|p| p.contains("apps/growth/helper")),
        "the draft version's file is gone"
    );
    assert!(tries.started.lock().unwrap().is_empty(), "no Job is left");
    // A later tick runs nothing again for the head that has its card.
    ticks_for(&keeper, &door, 2).await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);

    // A slow image: proposed, its card saying what its start comes to.
    *tries.seen.lock().unwrap() = None;
    let slow = keeper
        .host
        .open_change_as(declared_agent("slow"), "alice")
        .unwrap();
    tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    let resuming = "actor growth/slow--p1 is still resuming, retry";
    *tries.seen.lock().unwrap() = Some(tenir_keeper::agent_trial::Seen {
        answers: vec![
            tenir_keeper::agent_trial::Answer {
                status: 503,
                after_ms: 9_010,
                sent_ms: 0,
                said: resuming.into(),
                door: None,
                class: tenir_keeper::agent_trial::classify(503, resuming, None, false),
            },
            tenir_keeper::agent_trial::Answer {
                status: 200,
                after_ms: 12_000,
                sent_ms: 9_010,
                said: "ok".into(),
                door: None,
                class: tenir_keeper::agent_trial::classify(200, "ok", None, true),
            },
        ],
        ended: Some(204),
        error: None,
        cut: false,
    });
    tick_until(&keeper, &door, 12, |k| {
        trial_entries(k).is_empty() && card_of(k, &slow).is_some()
    })
    .await;
    let card = card_of(&keeper, &slow).unwrap();
    assert!(card.contains("cold start 12.0 s"), "{card}");
    assert!(
        card.contains(tenir_keeper::agent_trial::PULL_WORDS),
        "{card}"
    );
    assert!(
        card.contains(&tenir_keeper::agent_trial::over_the_limit()),
        "{card}"
    );
    assert!(
        card.contains("raise allocation.cpu to 1500m or more"),
        "{card}"
    );
    assert!(
        !bodies(&keeper, &slow)
            .iter()
            .any(|b| b.contains("does not propose")),
        "a slow start refuses nothing"
    );

    // An image whose ready path answers 404: refused, and its draft version
    // taken off.
    *tries.seen.lock().unwrap() = None;
    let broken = keeper
        .host
        .open_change_as(declared_agent("broken"), "alice")
        .unwrap();
    tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    *tries.seen.lock().unwrap() = Some(tenir_keeper::agent_trial::Seen {
        answers: vec![tenir_keeper::agent_trial::Answer {
            status: 404,
            after_ms: 1_200,
            sent_ms: 0,
            said: "not found".into(),
            door: None,
            class: tenir_keeper::agent_trial::classify(404, "not found", None, true),
        }],
        ended: Some(204),
        error: None,
        cut: false,
    });
    let statuses = tick_until(&keeper, &door, 12, |k| {
        trial_entries(k).is_empty()
            && bodies(k, &broken)
                .iter()
                .any(|b| b.contains("does not propose"))
    })
    .await;
    assert!(
        statuses.iter().any(|s| matches!(s,
            Status::Opened { title, .. } if title == "End the trial of growth/broken on lab")),
        "{statuses:#?}"
    );
    let refusal = bodies(&keeper, &broken)
        .into_iter()
        .find(|b| b.contains("does not propose"))
        .unwrap();
    assert!(refusal.contains("answered 404 `not found`"), "{refusal}");
    assert!(
        refusal.contains(tenir_keeper::agent_trial::WHAT_NEXT),
        "{refusal}"
    );
    assert!(
        card_of(&keeper, &broken).is_none(),
        "a refused image gets no card"
    );
    assert!(
        !main_now(&keeper)
            .files
            .keys()
            .any(|p| p.contains("apps/growth/helper")
                || p.contains("apps/growth/slow")
                || p.contains("apps/growth/broken")),
        "the draft versions' files are gone"
    );

    // A keeper that restarts does not run the refused head again: the
    // refusal on its pull request says it was read.
    let again = {
        let host = LocalHost::open(
            dir.path(),
            "tenir[bot]",
            Identity {
                name: "tenir[bot]".into(),
                email: "tenir@example.test".into(),
            },
            Box::new(|_| Gate::Passed),
        )
        .unwrap();
        let mut checks = tenir_keeper::checks::platform::PlatformChecks::new(door.clone());
        checks.attempts = 1;
        checks.pause = std::time::Duration::ZERO;
        let source = GitDir(host.repository().to_owned());
        let mut keeper = Keeper::new(lab(), host, source, packs())
            .with_trials(tries.clone())
            .with(tenir_keeper::NoEngine, checks, inputs());
        keeper.driver_pass = std::time::Duration::ZERO;
        keeper
    };
    *tries.seen.lock().unwrap() = None;
    let statuses = ticks_for(&again, &door, 4).await;
    assert_eq!(
        tries.starts.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "{statuses:#?}"
    );
    assert!(trial_entries(&again).is_empty(), "{statuses:#?}");
}

/// The trial's entry gives its candidate route an answer time of at least
/// 10 seconds, whatever the draft says, so that the door's timeout does not
/// cut the router's holds of a request; a longer one stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_trial_s_entry_answers_within_ten_seconds_at_least() {
    for (declared, entry_seconds) in [("2s", 10), ("30s", 30)] {
        let record = all_placed();
        let door = Door::default();
        let dir = TempDir::new().unwrap();
        let tries = Arc::new(Tries::default());
        let keeper = trial_keeper(&dir, &record, &door, &tries);
        keeper
            .host
            .open_change_as(
                declared_in("growth", "quick", &format!("  answerWithin: {declared}\n")),
                "alice",
            )
            .unwrap();
        tick_until(&keeper, &door, 12, |_| {
            !tries.started.lock().unwrap().is_empty()
        })
        .await;
        let entry = trial_entries(&keeper).pop().expect("the trial's entry");
        assert_eq!(
            entry.serve.answer_within.as_ref().map(|d| d.seconds()),
            Some(entry_seconds),
            "declared {declared}"
        );
    }
}

/// A declaration that asks for 32 CPU and 500 sessions at once gets a trial
/// of one session at the charter's draft allocation, and opens no change of
/// the worker pool, before its card or after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_huge_declaration_gets_a_trial_of_one_session_at_the_draft_allocation_and_no_pool_change()
{
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let huge = keeper
        .host
        .open_change_as(
            declared_in(
                "growth",
                "huge",
                "allocation: { cpu: \"32\", memory: 128Gi, atOnce: 500 }\n",
            ),
            "alice",
        )
        .unwrap();
    let mut statuses = tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    let entry = trial_entries(&keeper).pop().expect("the trial's entry");
    assert_eq!(entry.allocation.cpu.as_str(), "1");
    assert_eq!(entry.allocation.memory.as_str(), "2Gi");
    assert_eq!(entry.allocation.at_once, 1);
    assert_eq!(entry.serve.sessions_max(), 1);
    *tries.seen.lock().unwrap() = Some(started_in(9_000));
    statuses.extend(
        tick_until(&keeper, &door, 8, |k| {
            card_of(k, &huge).is_some() && trial_entries(k).is_empty()
        })
        .await,
    );
    let opened: Vec<&String> = statuses
        .iter()
        .filter_map(|s| match s {
            Status::Opened { title, .. } => Some(title),
            _ => None,
        })
        .collect();
    assert_eq!(
        opened,
        [
            "Try growth/huge on lab",
            "End the trial of growth/huge on lab"
        ],
        "{statuses:#?}"
    );
    let workers = |r: &Snapshot| {
        r.platforms[&lab()]
            .component("tenir-workers")
            .map(|c| c.parameters.clone())
    };
    assert_eq!(workers(&main_now(&keeper)), workers(&record));
    // 9 s at 1 CPU is about 0.3 s at the 32 declared: the card says which
    // way the declared size goes.
    let card = card_of(&keeper, &huge).unwrap();
    assert!(card.contains("you declared 32 CPU and 128Gi"), "{card}");
    assert!(card.contains("should take less, about 0.2 s"), "{card}");
}

/// Where no worker has room for the trial's one session, the image is not
/// tried, the card says why, and nothing runs again: no retry, and the
/// draft version comes off.
#[tokio::test(flavor = "multi_thread")]
async fn with_no_room_for_the_one_session_the_card_says_not_tried_and_nothing_runs_again() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let full = keeper
        .host
        .open_change_as(declared_agent("full"), "alice")
        .unwrap();
    tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    *tries.seen.lock().unwrap() = Some(tenir_keeper::agent_trial::Seen {
        answers: vec![tenir_keeper::agent_trial::Answer {
            status: 503,
            after_ms: 5_000,
            sent_ms: 0,
            said: "no worker has room for the actor".into(),
            door: None,
            class: tenir_keeper::agent_trial::classify(
                503,
                "no worker has room for the actor",
                None,
                false,
            ),
        }],
        ended: Some(204),
        error: None,
        cut: false,
    });
    tick_until(&keeper, &door, 8, |k| {
        card_of(k, &full).is_some() && trial_entries(k).is_empty()
    })
    .await;
    let card = card_of(&keeper, &full).unwrap();
    assert!(
        card.contains(
            "Trial run:       not tried: no worker of the pool had room for its one session"
        ),
        "{card}"
    );
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(trial_entries(&keeper).is_empty());
}

/// Each condition of a trial that does not hold is said on the card, and
/// the keeper places nothing and starts no Job for it: a team with no agent
/// placed, a charter that does not let Tenir place the draft version alone,
/// no guard on the keeper's right, and where the gate would refuse the
/// trial's entry: a charter that names no registry, and a task's file of
/// the declared agent's name on main.
#[tokio::test(flavor = "multi_thread")]
async fn a_trial_that_would_need_a_person_s_approval_is_not_run_and_the_card_says_which_condition()
{
    type Case = (
        Snapshot,
        Option<&'static str>,
        &'static str,
        &'static str,
        &'static str,
    );
    let ask = with_charter(&all_placed(), |c| {
        c.replace("workload-same-version: alone", "workload-same-version: ask")
    });
    // The platform with no worker pool: not built as it stands.
    let mut unbuilt = all_placed();
    {
        let platform = unbuilt.platforms.get_mut(&lab()).unwrap();
        platform
            .components
            .retain(|c| c.pack.as_str() != "worker-pool");
        let text = serde_saphyr::to_string(&*platform).unwrap();
        unbuilt
            .files
            .insert("platform/lab/platform.yaml".into(), text.into_bytes());
    }
    let no_agents_allowed = with_charter(&all_placed(), no_agents);
    let no_draft = with_charter(&all_placed(), |c| {
        c.replace(
            "  draft: { cpu: \"1\", memory: 2Gi, atOnce: 1, expiresAfter: 72h }\n",
            "",
        )
    });
    let no_registry = with_charter(&all_placed(), |c| {
        c.replace("  registry: ghcr.io/acme/agents\n", "")
    });
    // A task's file of the declared agent's name on main, which plans
    // nothing: the gate refuses a trial over it, and the keeper places none.
    let task_of_the_name = with(
        &all_placed(),
        &Files::from([(
            "workloads/growth/untried/workload.yaml".to_owned(),
            Some(
                b"kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/untried:1.0\n"
                    .to_vec(),
            ),
        )]),
    );
    let cases: [Case; 8] = [
        (
            task_of_the_name,
            None,
            "growth",
            "alice",
            "the gate refuses its draft version: places a trial of growth/untried, whose file in the record is not an agent's",
        ),
        (
            no_registry,
            None,
            "growth",
            "alice",
            "the charter names no registry, and a trial that no person approved runs only an image Tenir staged there",
        ),
        (
            unbuilt,
            None,
            "growth",
            "alice",
            "the platform for agents is not built as it stands",
        ),
        (
            no_agents_allowed,
            None,
            "growth",
            "alice",
            "the charter does not allow agents",
        ),
        (
            no_draft,
            None,
            "growth",
            "alice",
            "the charter has no draft allocation",
        ),
        (
            placed(&["growth/notes", "growth/release-helper"]),
            None,
            "claims",
            "carol",
            "claims has no agent placed yet",
        ),
        (
            ask,
            None,
            "growth",
            "alice",
            "the charter does not let Tenir place its draft version alone",
        ),
        (
            all_placed(),
            Some(
                "the guard that lets the keeper start only the trial's own Job in tenir-runs-growth is not on the cluster",
            ),
            "growth",
            "alice",
            "the guard that lets the keeper start only the trial's own Job",
        ),
    ];
    for (record, no_guard, team, author, said) in cases {
        let door = Door::default();
        let dir = TempDir::new().unwrap();
        let tries = Arc::new(Tries::default());
        *tries.no_guard.lock().unwrap() = no_guard.map(str::to_owned);
        let keeper = trial_keeper(&dir, &record, &door, &tries);
        let declared = keeper
            .host
            .open_change_as(declared_in(team, "untried", ""), author)
            .unwrap();
        let statuses = tick_until(&keeper, &door, 8, |k| card_of(k, &declared).is_some()).await;
        let card = card_of(&keeper, &declared).unwrap();
        assert!(card.contains("Trial run:       not tried: "), "{card}");
        assert!(card.contains(said), "{said}: {card}");
        assert!(
            card.contains("needs nothing a person must approve"),
            "{card}"
        );
        assert!(
            !statuses
                .iter()
                .any(|s| matches!(s, Status::Opened { title, .. } if title.starts_with("Try "))),
            "{statuses:#?}"
        );
        assert!(trial_entries(&keeper).is_empty());
        assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}

/// A trial whose result is not read in time is ended, and its card says so;
/// a declaration that is closed ends its trial at once; a second open
/// declaration of the same agent waits for the first's trial and replaces
/// nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_unread_trial_is_ended_in_time_a_closed_declaration_ends_its_trial_and_two_do_not_clash()
{
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let mut keeper = trial_keeper(&dir, &record, &door, &tries);
    let first = keeper
        .host
        .open_change_as(declared_agent("twice"), "alice")
        .unwrap();
    tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    // A second declaration of the same agent: it waits, and the first's
    // entry stays.
    let mut second_change = declared_agent("twice");
    second_change.branch = "declare/growth/twice-again".into();
    let second = keeper.host.open_change_as(second_change, "bob").unwrap();
    ticks_for(&keeper, &door, 2).await;
    let entries = trial_entries(&keeper);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].trial, Some(first.number));
    assert!(
        bodies(&keeper, &second)
            .iter()
            .any(|b| b.contains(&format!("#{} declares `growth/twice` too", first.number))),
        "{:#?}",
        bodies(&keeper, &second)
    );
    // The first's result is not read in time: ended, and its card says so.
    keeper.trial_read_within = std::time::Duration::ZERO;
    tick_until(&keeper, &door, 8, |k| card_of(k, &first).is_some()).await;
    let card = card_of(&keeper, &first).unwrap();
    assert!(
        card.contains("Tenir could not read its result within 0 minutes of placing its draft version, and ended it"),
        "{card}"
    );
    // The second is tried next; its declaration closes while its trial
    // runs, and its draft version comes off at once.
    keeper.trial_read_within = std::time::Duration::from_secs(3600);
    tick_until(&keeper, &door, 12, |k| {
        trial_entries(k)
            .iter()
            .any(|a| a.trial == Some(second.number))
    })
    .await;
    keeper.host.close(&second).unwrap();
    let statuses = tick_until(&keeper, &door, 6, |k| trial_entries(k).is_empty()).await;
    // Its Job is deleted by the keeper, not left to its time to live.
    assert!(
        tries.ended.lock().unwrap().contains(&second.number),
        "{:?}",
        tries.ended.lock().unwrap()
    );
    assert!(
        statuses.iter().any(|s| matches!(s,
            Status::Opened { title, .. } if title == "End the trial of growth/twice on lab")),
        "{statuses:#?}"
    );
}

/// While a trial runs, the status views say its draft version is on trial
/// for its declaration, and never show it as a retired workload.
#[test]
fn the_status_views_say_a_draft_version_on_trial_and_never_a_retired_workload() {
    let mut record = all_placed();
    let notes = workload("growth/notes");
    let mut entry = PlacedAgent::of(
        &workload("growth/helper"),
        &record.workloads[&notes].workload,
        None,
    )
    .unwrap();
    entry.trial = Some(7);
    let platform = record.platforms.get_mut(&lab()).unwrap();
    platform.agents.push(entry);
    platform.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
    let views = tenir_keeper::state::workload_views(&record, &lab(), &[], &[]);
    let helper = views
        .iter()
        .find(|v| v.workload == "growth/helper")
        .expect("a view of the draft version");
    assert_eq!(
        helper.state,
        tenir_keeper::state::WorkloadState::Proposed,
        "{helper:#?}"
    );
    assert!(helper.because.contains("on trial for #7"), "{helper:#?}");
    assert_eq!(helper.change, Some(7));
}

/// A card names the main it was made on. When main moves in what the card
/// reads, here the charter, the keeper posts a new card on main as it is,
/// which `tenir accept` waits for; a move of the platform file alone, as
/// every trial's draft version brings, leaves the card as it is, and so
/// does a move of other workloads that changes nothing the card
/// says. The card
/// made again carries the trial that ran for the first, and says when it
/// ran: the image, its ready path and what the trial runs with are the
/// same, so no new trial runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_is_made_again_when_main_moves_in_what_it_reads() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    tick_until(&keeper, &door, 16, |k| {
        card_of(k, &helper).is_some() && trial_entries(k).is_empty()
    })
    .await;
    let cards = |k: &DoorKeeper| {
        bodies(k, &helper)
            .into_iter()
            .filter(|b| b.contains(tenir_keeper::draft::DRAFTED))
            .count()
    };
    let first = card_of(&keeper, &helper).unwrap();
    // Main moved since the card by the trial's end alone, in the platform
    // file: the card stays.
    let main = futures_lite_block(keeper.host.head());
    let card_main = tenir_githost::drafted::card_main(&first).expect("the card names its main");
    assert_ne!(card_main, main);
    ticks_for(&keeper, &door, 2).await;
    assert_eq!(cards(&keeper), 1, "nothing it reads moved: one card");
    // A neighbour of growth's changes on main in a way that changes
    // nothing the card says: the card stays.
    let notes = "workloads/growth/notes/workload.yaml";
    let now = futures_lite_block(keeper.host.head());
    let (on_main, _) = Snapshot::from_git(keeper.host.repository(), &now.0).unwrap();
    let neighbour = keeper
        .host
        .open_change(tenir_githost::NewChange {
            branch: "notes-note".into(),
            title: "A note on growth/notes".into(),
            body: String::new(),
            files: [(
                notes.to_owned(),
                Some([on_main.files[notes].as_slice(), b"# a note\n"].concat()),
            )]
            .into(),
        })
        .await
        .unwrap();
    keeper.host.approve(&neighbour, "avery").unwrap();
    keeper.host.merge(&neighbour).await.unwrap();
    ticks_for(&keeper, &door, 2).await;
    assert_eq!(
        cards(&keeper),
        1,
        "a neighbour moved, and the card still holds: one card"
    );
    // growth/notes now runs four times as many sessions at once: fewer of
    // the helper's fit beside it, so the card says something else, and the
    // keeper makes it again, once.
    let now = futures_lite_block(keeper.host.head());
    let (on_main, _) = Snapshot::from_git(keeper.host.repository(), &now.0).unwrap();
    let bigger = String::from_utf8(on_main.files[notes].clone())
        .unwrap()
        .replace(
            "allocation: { cpu: 250m, memory: 512Mi, atOnce: 5 }",
            "allocation: { cpu: 250m, memory: 512Mi, atOnce: 20 }",
        );
    assert!(bigger.contains("atOnce: 20"), "{bigger}");
    let neighbour = keeper
        .host
        .open_change(tenir_githost::NewChange {
            branch: "notes-bigger".into(),
            title: "More sessions of growth/notes at once".into(),
            body: String::new(),
            files: [(notes.to_owned(), Some(bigger.into_bytes()))].into(),
        })
        .await
        .unwrap();
    keeper.host.approve(&neighbour, "avery").unwrap();
    keeper.host.merge(&neighbour).await.unwrap();
    tick_until(&keeper, &door, 16, |k| cards(k) == 2).await;
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(cards(&keeper), 2, "the card is made again once");
    let remade = bodies(&keeper, &helper)
        .into_iter()
        .rfind(|b| b.contains(tenir_keeper::draft::DRAFTED))
        .unwrap();
    assert_ne!(
        tenir_githost::drafted::card_main(&remade),
        tenir_githost::drafted::card_main(&first)
    );
    let first = remade;
    // ops change the charter on main.
    let charter = String::from_utf8(record.files["charter/lab.yaml"].clone()).unwrap();
    let edited = keeper
        .host
        .open_change(tenir_githost::NewChange {
            branch: "charter-notify".into(),
            title: "Name a channel".into(),
            body: String::new(),
            files: [(
                "charter/lab.yaml".to_owned(),
                Some(
                    charter
                        .replace("allocation: ask", "allocation: ask\n# a note")
                        .into_bytes(),
                ),
            )]
            .into(),
        })
        .await
        .unwrap();
    keeper.host.approve(&edited, "avery").unwrap();
    keeper.host.merge(&edited).await.unwrap();
    let statuses = tick_until(&keeper, &door, 16, |k| cards(k) == 3).await;
    let second = bodies(&keeper, &helper)
        .into_iter()
        .rfind(|b| b.contains(tenir_keeper::draft::DRAFTED))
        .unwrap();
    assert_ne!(
        tenir_githost::drafted::card_main(&second),
        tenir_githost::drafted::card_main(&first)
    );
    assert!(
        !statuses
            .iter()
            .any(|s| matches!(s, Status::Opened { title, .. } if title.starts_with("Try "))),
        "{statuses:#?}"
    );
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(second.contains("cold start 1.4 s"), "{second}");
    assert!(
        second.contains("for an earlier card of this pull request, and is not run again"),
        "{second}"
    );
    // Main moves again: the third card carries the same trial still.
    let edited = keeper
        .host
        .open_change(tenir_githost::NewChange {
            branch: "charter-notify-again".into(),
            title: "Name a channel again".into(),
            body: String::new(),
            files: [(
                "charter/lab.yaml".to_owned(),
                Some(
                    charter
                        .replace("allocation: ask", "allocation: ask\n# another note")
                        .into_bytes(),
                ),
            )]
            .into(),
        })
        .await
        .unwrap();
    keeper.host.approve(&edited, "avery").unwrap();
    keeper.host.merge(&edited).await.unwrap();
    tick_until(&keeper, &door, 16, |k| cards(k) == 4).await;
    let third = bodies(&keeper, &helper)
        .into_iter()
        .rfind(|b| b.contains(tenir_keeper::draft::DRAFTED))
        .unwrap();
    assert!(third.contains("cold start 1.4 s"), "{third}");
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// An agent's card reads the agents it reaches, in any team: when claims
/// lets growth/helper call claims/intake, what the gate would say of the
/// helper changes, and the keeper makes its card again, once; a change of
/// claims' that changes nothing the card says brings no new card.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_is_made_again_once_when_an_agent_it_reaches_in_another_team_moves() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(
            declared_in("growth", "helper", "reach:\n  agents: [claims/intake]\n"),
            "alice",
        )
        .unwrap();
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    tick_until(&keeper, &door, 16, |k| {
        card_of(k, &helper).is_some() && trial_entries(k).is_empty()
    })
    .await;
    let cards = |k: &DoorKeeper| {
        bodies(k, &helper)
            .into_iter()
            .filter(|b| b.contains(tenir_keeper::draft::DRAFTED))
            .count()
    };
    let first = card_of(&keeper, &helper).unwrap();
    assert!(
        first.contains("does not list growth/helper among its callers"),
        "{first}"
    );
    ticks_for(&keeper, &door, 2).await;
    assert_eq!(cards(&keeper), 1);
    let intake = "workloads/claims/intake/workload.yaml";
    let claims_change = |branch: &str, edit: &dyn Fn(&str) -> String| {
        let now = futures_lite_block(keeper.host.head());
        let (on_main, _) = Snapshot::from_git(keeper.host.repository(), &now.0).unwrap();
        let text = String::from_utf8(on_main.files[intake].clone()).unwrap();
        let edited = edit(&text);
        assert_ne!(edited, text);
        tenir_githost::NewChange {
            branch: branch.into(),
            title: format!("claims: {branch}"),
            body: String::new(),
            files: [(intake.to_owned(), Some(edited.into_bytes()))].into(),
        }
    };
    // A note in intake's file: nothing the helper's card says changes.
    let note = keeper
        .host
        .open_change(claims_change("intake-note", &|t| format!("{t}# a note\n")))
        .await
        .unwrap();
    keeper.host.approve(&note, "carol").unwrap();
    keeper.host.merge(&note).await.unwrap();
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(cards(&keeper), 1, "another team moved, and the card holds");
    // claims lets the helper call intake.
    let callers = keeper
        .host
        .open_change(claims_change("intake-callers", &|t| {
            t.replace(
                "callers: [\"pod:helpdesk/web\"]",
                "callers: [\"pod:helpdesk/web\", growth/helper]",
            )
        }))
        .await
        .unwrap();
    keeper.host.approve(&callers, "carol").unwrap();
    keeper.host.merge(&callers).await.unwrap();
    tick_until(&keeper, &door, 16, |k| cards(k) == 2).await;
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(cards(&keeper), 2, "the card is made again once");
    let second = bodies(&keeper, &helper)
        .into_iter()
        .rfind(|b| b.contains(tenir_keeper::draft::DRAFTED))
        .unwrap();
    assert!(
        !second.contains("does not list growth/helper among its callers"),
        "{second}"
    );
}

/// A trial that failed for a passing reason, here a Job that could not ask
/// the door, is carried by no later card: when main moves in what the card
/// reads, the card is made again from a new trial.
#[tokio::test(flavor = "multi_thread")]
async fn a_trial_that_failed_for_a_passing_reason_is_run_again_for_the_next_card() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    *tries.seen.lock().unwrap() = Some(tenir_keeper::agent_trial::Seen {
        error: Some("asking the door: connection refused".into()),
        ..Default::default()
    });
    tick_until(&keeper, &door, 16, |k| {
        card_of(k, &helper).is_some() && trial_entries(k).is_empty()
    })
    .await;
    let first = card_of(&keeper, &helper).unwrap();
    assert!(first.contains("could not ask the door"), "{first}");
    assert!(!first.contains("tenir:trial-run"), "{first}");
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    let charter = String::from_utf8(record.files["charter/lab.yaml"].clone()).unwrap();
    let edited = keeper
        .host
        .open_change(tenir_githost::NewChange {
            branch: "charter-notify".into(),
            title: "Name a channel".into(),
            body: String::new(),
            files: [(
                "charter/lab.yaml".to_owned(),
                Some(
                    charter
                        .replace("allocation: ask", "allocation: ask\n# a note")
                        .into_bytes(),
                ),
            )]
            .into(),
        })
        .await
        .unwrap();
    keeper.host.approve(&edited, "avery").unwrap();
    keeper.host.merge(&edited).await.unwrap();
    tick_until(&keeper, &door, 20, |k| {
        bodies(k, &helper)
            .iter()
            .filter(|b| b.contains(tenir_keeper::draft::DRAFTED))
            .count()
            == 2
            && trial_entries(k).is_empty()
    })
    .await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 2);
    let second = bodies(&keeper, &helper)
        .into_iter()
        .rfind(|b| b.contains(tenir_keeper::draft::DRAFTED))
        .unwrap();
    assert!(second.contains("cold start 1.4 s"), "{second}");
}

/// A trial's mark in a card that another account edited is not carried,
/// though the card keeps Tenir as its author: anyone who may write to the
/// record may edit any comment. Here the mark of a pass is rewritten into
/// a faster one, and the next card runs the trial again, which refuses the
/// image, where the forged mark would have carried a pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_trial_s_mark_that_another_account_edited_is_not_carried() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    tick_until(&keeper, &door, 16, |k| {
        card_of(k, &helper).is_some() && trial_entries(k).is_empty()
    })
    .await;
    let comments = futures_lite_block(keeper.host.comments(&helper));
    let at = comments
        .iter()
        .position(|c| c.body.contains(tenir_keeper::draft::DRAFTED))
        .unwrap();
    let card = comments[at].body.clone();
    assert_eq!(comments[at].author, "tenir[bot]", "{comments:#?}");
    let mark = card
        .lines()
        .find(|l| tenir_keeper::agent_trial::has_run_mark(l))
        .expect("a pass's mark")
        .to_owned();
    let key = mark.split_whitespace().nth(2).unwrap().to_owned();
    let (_, ran_at) = tenir_keeper::agent_trial::earlier_run(&card, &key).unwrap();
    // Mallory, who may write to the record, rewrites the mark.
    let forged = tenir_keeper::agent_trial::run_mark(&tenir_keeper::draft::TrialRun {
        hash: key.clone(),
        at: ran_at,
        carried: false,
        seen: started_in(100),
    });
    keeper
        .host
        .edit_comment_as(&helper, at, "mallory", &card.replace(&mark, &forged))
        .unwrap();
    // The image's next trial refuses it.
    *tries.seen.lock().unwrap() = Some(tenir_keeper::agent_trial::Seen {
        answers: vec![tenir_keeper::agent_trial::Answer {
            status: 404,
            after_ms: 1_200,
            sent_ms: 0,
            said: "not found".into(),
            door: None,
            class: tenir_keeper::agent_trial::Class::Agent,
        }],
        ended: Some(204),
        error: None,
        cut: false,
    });
    let charter = String::from_utf8(record.files["charter/lab.yaml"].clone()).unwrap();
    let edited = keeper
        .host
        .open_change(tenir_githost::NewChange {
            branch: "charter-notify".into(),
            title: "Name a channel".into(),
            body: String::new(),
            files: [(
                "charter/lab.yaml".to_owned(),
                Some(
                    charter
                        .replace("allocation: ask", "allocation: ask\n# a note")
                        .into_bytes(),
                ),
            )]
            .into(),
        })
        .await
        .unwrap();
    keeper.host.approve(&edited, "avery").unwrap();
    keeper.host.merge(&edited).await.unwrap();
    let answered = |k: &DoorKeeper| {
        futures_lite_block(k.host.comments(&helper))
            .into_iter()
            .skip(at + 1)
            .any(|c| {
                c.author == "tenir[bot]"
                    && (c.body.contains(tenir_keeper::draft::DRAFTED)
                        || c.body.contains("does not propose"))
            })
    };
    tick_until(&keeper, &door, 20, |k| {
        answered(k) && trial_entries(k).is_empty()
    })
    .await;
    let said = bodies(&keeper, &helper);
    assert_eq!(
        tries.starts.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "tried again: {said:#?}"
    );
    assert!(
        said.iter().any(|b| b.contains("does not propose")),
        "{said:#?}"
    );
    assert!(
        !said
            .iter()
            .skip(at + 1)
            .any(|b| b.contains("is not run again")),
        "nothing carried: {said:#?}"
    );
}

/// Only a pass with a start measured on a clean line is carried. A refusal
/// is not: the next head of the same image runs the trial again, by which
/// time the image is on the worker. Nor is a pass with no measured start:
/// when main moves in what its card reads, the card is made from a new
/// trial.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_pass_with_a_measured_start_is_carried() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let answer = |status: u16, sent_ms: u64, after_ms: u64, said: &str, class| {
        tenir_keeper::agent_trial::Answer {
            status,
            after_ms,
            sent_ms,
            said: said.into(),
            door: None,
            class,
        }
    };
    let seen = |answers| tenir_keeper::agent_trial::Seen {
        answers,
        ended: Some(204),
        error: None,
        cut: false,
    };
    use tenir_keeper::agent_trial::Class;
    // Refused for its ready path's 404, then pushed again with the same
    // image: tried again.
    let broken = keeper
        .host
        .open_change_as(declared_agent("broken"), "alice")
        .unwrap();
    *tries.seen.lock().unwrap() =
        Some(seen(vec![answer(404, 0, 1_200, "not found", Class::Agent)]));
    tick_until(&keeper, &door, 16, |k| {
        trial_entries(k).is_empty()
            && bodies(k, &broken)
                .iter()
                .any(|b| b.contains("does not propose"))
    })
    .await;
    assert!(
        !bodies(&keeper, &broken)
            .iter()
            .any(|b| b.contains("tenir:trial-run")),
        "a refusal writes no mark"
    );
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    let mut again = declared_agent("broken");
    let file = again.files.values_mut().next().unwrap().as_mut().unwrap();
    file.extend_from_slice(b"# fixed\n");
    keeper
        .host
        .push_to_change_as(&broken, again.files, "alice")
        .unwrap();
    tick_until(&keeper, &door, 20, |k| {
        card_of(k, &broken).is_some() && trial_entries(k).is_empty()
    })
    .await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(
        card_of(&keeper, &broken)
            .unwrap()
            .contains("cold start 1.4 s")
    );
    // A pass with no measured start, here after the door's Envoy words:
    // no mark, and a new trial when main moves in what the card reads.
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    *tries.seen.lock().unwrap() = Some(seen(vec![
        answer(503, 0, 3, "envoy overloaded", Class::Envoy),
        answer(200, 3_003, 4_303, "ok", Class::Agent),
    ]));
    tick_until(&keeper, &door, 16, |k| {
        card_of(k, &helper).is_some() && trial_entries(k).is_empty()
    })
    .await;
    let first = card_of(&keeper, &helper).unwrap();
    assert!(first.contains("cold start: not measured"), "{first}");
    assert!(!first.contains("tenir:trial-run"), "{first}");
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    let charter = String::from_utf8(record.files["charter/lab.yaml"].clone()).unwrap();
    let edited = keeper
        .host
        .open_change(tenir_githost::NewChange {
            branch: "charter-notify".into(),
            title: "Name a channel".into(),
            body: String::new(),
            files: [(
                "charter/lab.yaml".to_owned(),
                Some(
                    charter
                        .replace("allocation: ask", "allocation: ask\n# a note")
                        .into_bytes(),
                ),
            )]
            .into(),
        })
        .await
        .unwrap();
    keeper.host.approve(&edited, "avery").unwrap();
    keeper.host.merge(&edited).await.unwrap();
    tick_until(&keeper, &door, 20, |k| {
        bodies(k, &helper)
            .iter()
            .filter(|b| b.contains(tenir_keeper::draft::DRAFTED))
            .count()
            == 2
            && trial_entries(k).is_empty()
    })
    .await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 4);
}

/// A trial that runs again for the same entry, here after a card that
/// found no room and a move of main in what it reads, waits for the door
/// to serve its draft version again: the keeper forgets what it saw of an
/// agent once it is taken off, so the Job does not start while the door
/// holds the routes of a main without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_trial_run_again_waits_for_the_door_to_serve_its_draft_version_again() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let full = keeper
        .host
        .open_change_as(declared_agent("full"), "alice")
        .unwrap();
    tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    *tries.seen.lock().unwrap() = Some(tenir_keeper::agent_trial::Seen {
        answers: vec![tenir_keeper::agent_trial::Answer {
            status: 503,
            after_ms: 5_000,
            sent_ms: 0,
            said: "no worker has room for the actor".into(),
            door: None,
            class: tenir_keeper::agent_trial::classify(
                503,
                "no worker has room for the actor",
                None,
                false,
            ),
        }],
        ended: Some(204),
        error: None,
        cut: false,
    });
    tick_until(&keeper, &door, 8, |k| {
        card_of(k, &full).is_some() && trial_entries(k).is_empty()
    })
    .await;
    *tries.seen.lock().unwrap() = None;
    // ops change the charter on main: the card is made again, and the
    // image is tried again, the same entry as before.
    let charter = String::from_utf8(record.files["charter/lab.yaml"].clone()).unwrap();
    let edited = keeper
        .host
        .open_change(tenir_githost::NewChange {
            branch: "charter-notify".into(),
            title: "Name a channel".into(),
            body: String::new(),
            files: [(
                "charter/lab.yaml".to_owned(),
                Some(
                    charter
                        .replace("allocation: ask", "allocation: ask\n# a note")
                        .into_bytes(),
                ),
            )]
            .into(),
        })
        .await
        .unwrap();
    keeper.host.approve(&edited, "avery").unwrap();
    keeper.host.merge(&edited).await.unwrap();
    // The door and the driver lag: they hold what main held before the
    // draft version came back.
    let lagging = main_now(&keeper);
    let mut placed_again = false;
    for _ in 0..16 {
        door.holding(&routes(&lagging), &routes(&lagging));
        door.files_of(&lagging);
        keeper.tick().await;
        if !trial_entries(&keeper).is_empty() {
            placed_again = true;
            break;
        }
    }
    assert!(placed_again, "the draft version was not placed again");
    for _ in 0..4 {
        door.holding(&routes(&lagging), &routes(&lagging));
        door.files_of(&lagging);
        keeper.tick().await;
    }
    assert_eq!(
        tries.starts.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the Job started while the door did not serve the draft version"
    );
    // Once the door serves it, the Job starts.
    tick_until(&keeper, &door, 8, |_| {
        tries.starts.load(std::sync::atomic::Ordering::SeqCst) == 2
    })
    .await;
}

/// What is accepted is what was tried: an image that the owner declares
/// after the card gets a card of its own, from a trial of its own, never
/// the old card's measurements.
#[tokio::test(flavor = "multi_thread")]
async fn an_image_changed_after_the_card_gets_a_new_card_and_a_new_trial() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    tick_until(&keeper, &door, 16, |k| {
        card_of(k, &helper).is_some() && trial_entries(k).is_empty()
    })
    .await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    let cards = |k: &DoorKeeper| {
        bodies(k, &helper)
            .into_iter()
            .filter(|b| b.contains(tenir_keeper::draft::DRAFTED))
            .collect::<Vec<_>>()
    };
    // alice declares another image on the same pull request.
    let mut again = declared_agent("helper");
    let file = again.files.values_mut().next().unwrap().as_mut().unwrap();
    *file = String::from_utf8(file.clone())
        .unwrap()
        .replace("helper:1.0", "helper:2.0")
        .into_bytes();
    keeper
        .host
        .push_to_change_as(&helper, again.files, "alice")
        .unwrap();
    *tries.seen.lock().unwrap() = Some(started_in(2_100));
    tick_until(&keeper, &door, 20, |k| {
        cards(k).len() == 2 && trial_entries(k).is_empty()
    })
    .await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 2);
    let second = cards(&keeper).pop().unwrap();
    assert!(second.contains("cold start 2.1 s"), "{second}");
    assert!(second.contains("ghcr.io/acme/helper:2.0"), "{second}");
}

/// The files of alice's declaration of `helper` with `image` and `more`
/// lines, for a push to its pull request.
fn helper_files(image: &str, more: &str) -> tenir_githost::Files {
    let mut files = declared_in("growth", "helper", more).files;
    let file = files.values_mut().next().unwrap().as_mut().unwrap();
    *file = String::from_utf8(file.clone())
        .unwrap()
        .replace("helper:1.0", image)
        .into_bytes();
    files
}

/// A carried pass is a measurement, judged again against the declaration
/// as it stands only for what the card says of its start: an image that
/// started in 6 s at the draft allocation's 1 CPU, declared again after
/// another image at 500m, carries that trial, runs none, and its card says
/// the start comes to 12 s at 500m, over what a resume may take. It is
/// proposed all the same: a carried pass never turns into a refusal.
#[tokio::test(flavor = "multi_thread")]
async fn a_carried_pass_is_judged_again_only_for_what_the_card_says_of_its_start() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    let cards = |k: &DoorKeeper| {
        bodies(k, &helper)
            .into_iter()
            .filter(|b| b.contains(tenir_keeper::draft::DRAFTED))
            .collect::<Vec<_>>()
    };
    *tries.seen.lock().unwrap() = Some(started_in(6_000));
    tick_until(&keeper, &door, 16, |k| {
        cards(k).len() == 1 && trial_entries(k).is_empty()
    })
    .await;
    assert!(cards(&keeper)[0].contains("cold start 6.0 s"));
    // Another image, tried on its own.
    keeper
        .host
        .push_to_change_as(&helper, helper_files("helper:2.0", ""), "alice")
        .unwrap();
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    tick_until(&keeper, &door, 20, |k| {
        cards(k).len() == 2 && trial_entries(k).is_empty()
    })
    .await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 2);
    // The first image again, at 500m.
    keeper
        .host
        .push_to_change_as(
            &helper,
            helper_files(
                "helper:1.0",
                "allocation: { cpu: 500m, memory: 2Gi, atOnce: 1 }\n",
            ),
            "alice",
        )
        .unwrap();
    let statuses = tick_until(&keeper, &door, 20, |k| cards(k).len() == 3).await;
    assert!(
        !statuses
            .iter()
            .any(|s| matches!(s, Status::Opened { title, .. } if title.starts_with("Try "))),
        "{statuses:#?}"
    );
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 2);
    let third = cards(&keeper).pop().unwrap();
    assert!(third.contains("cold start 6.0 s"), "{third}");
    assert!(
        third.contains(&format!(
            "about 12.0 s at your 500m CPU, by its CPU-seconds, which counts any pull as start: {}",
            tenir_keeper::agent_trial::over_the_limit()
        )),
        "{third}"
    );
    assert!(third.contains("is not run again"), "{third}");
    assert!(
        !bodies(&keeper, &helper)
            .iter()
            .any(|b| b.contains("does not propose")),
        "a carried pass never turns into a refusal"
    );
}

/// The number of the change the keeper opened with `title` among
/// `statuses`.
fn opened_as(statuses: &[Status], title: &str) -> Option<u64> {
    statuses.iter().find_map(|s| match s {
        Status::Opened { change, title: t } if t == title => Some(*change),
        _ => None,
    })
}

/// A person who closes the change that ends a trial is told so on the
/// declaration, and the draft version stays while the declaration is open;
/// once it is closed, Tenir opens the change again, under another name, and
/// the draft version comes off: a closed End change holds nothing for ever.
/// Only Tenir's own comment says it was told: a person's comment that holds
/// Tenir's mark of it does not stop it.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_end_change_is_said_and_opened_again_once_the_declaration_closes() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    let mut statuses = Vec::new();
    for _ in 0..16 {
        statuses.extend(ticks_for(&keeper, &door, 1).await);
        if opened_as(&statuses, "End the trial of growth/helper on lab").is_some() {
            break;
        }
    }
    let end = opened_as(&statuses, "End the trial of growth/helper on lab").expect("an End change");
    keeper
        .host
        .close(&tenir_githost::ChangeRef {
            number: end,
            branch: String::new(),
        })
        .unwrap();
    keeper
        .host
        .comment_as(
            &helper,
            "mallory",
            &format!("Told.\n\n<!-- tenir:declaration trial-end-closed {end} -->"),
        )
        .unwrap();
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(
        trial_entries(&keeper).len(),
        1,
        "the closed change holds it"
    );
    assert!(
        bodies(&keeper, &helper)
            .iter()
            .any(|b| b.contains(&format!("A person closed #{end}"))
                && b.contains("Tenir opens the change again")),
        "{:#?}",
        bodies(&keeper, &helper)
    );
    // alice closes her declaration: the change is opened again, and the
    // draft version comes off.
    keeper.host.close(&helper).unwrap();
    let statuses = tick_until(&keeper, &door, 8, |k| trial_entries(k).is_empty()).await;
    let again =
        opened_as(&statuses, "End the trial of growth/helper on lab").expect("opened again");
    assert_ne!(again, end);
    // Under another name than the closed one, which a person's close holds.
    let branch = futures_lite_block(keeper.host.change(&tenir_githost::ChangeRef {
        number: again,
        branch: String::new(),
    }))
    .change
    .branch;
    assert!(branch.ends_with("-again"), "{branch}");
}

/// A person who closes the change that places a trial's draft version
/// gets a card that says the image was not tried, and why.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_try_change_is_said_on_the_card_as_not_tried() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    let mut statuses = Vec::new();
    for _ in 0..12 {
        statuses.extend(ticks_for(&keeper, &door, 1).await);
        if opened_as(&statuses, "Try growth/helper on lab").is_some() {
            break;
        }
    }
    let try_change = opened_as(&statuses, "Try growth/helper on lab").expect("a Try change");
    keeper
        .host
        .close(&tenir_githost::ChangeRef {
            number: try_change,
            branch: String::new(),
        })
        .unwrap();
    tick_until(&keeper, &door, 6, |k| card_of(k, &helper).is_some()).await;
    let card = card_of(&keeper, &helper).unwrap();
    assert!(
        card.contains(&format!(
            "not tried: a person closed #{try_change}, the change that placed its draft version for the trial"
        )),
        "{card}"
    );
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// A Try change that never merges has a bound: past it, Tenir closes the
/// change and the card says the image was not tried, and why.
#[tokio::test(flavor = "multi_thread")]
async fn a_try_change_that_never_merges_is_closed_and_said_as_not_tried() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    // A gate that never passes Tenir's Try change.
    let host = host_gated(&dir, &record, Gate::Pending);
    let mut checks = tenir_keeper::checks::platform::PlatformChecks::new(door.clone());
    checks.attempts = 1;
    checks.pause = std::time::Duration::ZERO;
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(lab(), host, source, packs())
        .with_trials(tries.clone())
        .with(tenir_keeper::NoEngine, checks, inputs());
    keeper.driver_pass = std::time::Duration::ZERO;
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    let mut statuses = Vec::new();
    for _ in 0..12 {
        statuses.extend(ticks_for(&keeper, &door, 1).await);
        if opened_as(&statuses, "Try growth/helper on lab").is_some() {
            break;
        }
    }
    let try_change = opened_as(&statuses, "Try growth/helper on lab").expect("a Try change");
    keeper.trial_read_within = std::time::Duration::ZERO;
    tick_until(&keeper, &door, 6, |k| card_of(k, &helper).is_some()).await;
    let card = card_of(&keeper, &helper).unwrap();
    assert!(
        card.contains(&format!(
            "not tried: #{try_change}, the change that places its draft version for the trial, did not merge within 0 minutes, and Tenir closed it"
        )),
        "{card}"
    );
    let closed = keeper
        .host
        .change(&tenir_githost::ChangeRef {
            number: try_change,
            branch: String::new(),
        })
        .await
        .unwrap();
    assert_eq!(closed.state, tenir_githost::State::Closed);
}

/// A card the Git host refuses is recorded for its head: the trial is not
/// run again on every tick, and its draft version still comes off.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_the_host_refuses_starts_no_new_trial_on_every_tick() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let mut keeper = trial_keeper(&dir, &record, &door, &tries);
    keeper.draft_again_after = std::time::Duration::ZERO;
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    keeper.host.refuse_comments(&helper, true);
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    tick_until(&keeper, &door, 8, |k| trial_entries(k).is_empty()).await;
    ticks_for(&keeper, &door, 6).await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(trial_entries(&keeper).is_empty());
    // Once the host takes comments again, the card is posted with what
    // that one trial found.
    keeper.host.refuse_comments(&helper, false);
    tick_until(&keeper, &door, 4, |k| card_of(k, &helper).is_some()).await;
    let card = card_of(&keeper, &helper).unwrap();
    assert!(card.contains("cold start 1.4 s"), "{card}");
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A Job whose pod never started its container, held back as by a full
/// quota, has not run the image: past the bound, its card says not tried.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_whose_pod_never_started_says_not_tried() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    tries
        .pending
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    keeper.trial_read_within = std::time::Duration::ZERO;
    tick_until(&keeper, &door, 6, |k| card_of(k, &helper).is_some()).await;
    let card = card_of(&keeper, &helper).unwrap();
    assert!(
        card.contains("not tried: the trial's Job did not start its container within 0 minutes"),
        "{card}"
    );
}

/// growth/notes' entry on main now, if it is placed.
fn notes_entry(keeper: &DoorKeeper) -> Option<PlacedAgent> {
    main_now(keeper).platforms[&lab()]
        .agents
        .iter()
        .find(|a| a.workload.to_string() == "growth/notes")
        .cloned()
}

/// The callers growth/notes' file on main lists.
fn notes_callers(keeper: &DoorKeeper) -> Vec<String> {
    let main = main_now(keeper);
    let text = std::str::from_utf8(&main.files["platform/lab/apps/growth/notes.yaml"])
        .unwrap()
        .to_owned();
    let documents: Vec<serde_json::Value> = serde_saphyr::from_multiple(&text).unwrap();
    let data = documents
        .iter()
        .find(|d| d["kind"] == "ConfigMap")
        .and_then(|d| d["data"]["agent.yaml"].as_str())
        .unwrap();
    tenir_record::agent::AgentFile::read(data)
        .unwrap()
        .settings
        .callers
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// The titles of the changes the statuses opened.
fn opened_titles(statuses: &[Status]) -> Vec<String> {
    statuses
        .iter()
        .filter_map(|s| match s {
            Status::Opened { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

/// What a trial's Job saw of an agent whose ready path answered `status`.
fn answered(status: u16, said: &str) -> tenir_keeper::agent_trial::Seen {
    tenir_keeper::agent_trial::Seen {
        answers: vec![tenir_keeper::agent_trial::Answer {
            status,
            after_ms: 900,
            sent_ms: 0,
            said: said.into(),
            door: None,
            class: tenir_keeper::agent_trial::classify(status, said, None, true),
        }],
        ended: Some(204),
        error: None,
        cut: false,
    }
}

/// growth/notes is accepted, and growth has release-helper placed before
/// this release, with no mark.
fn notes_to_place() -> Snapshot {
    placed(&["claims/intake", "growth/release-helper"])
}

/// Ticks until notes is placed with the mark and its trial's Job started;
/// the statuses seen.
async fn notes_tried(keeper: &DoorKeeper, door: &Door, tries: &Tries) -> Vec<Status> {
    tick_until(keeper, door, 20, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await
}

/// An accepted agent's first placement carries the mark: its file lists
/// the team's trial account alone, so no caller is let in. Once the door
/// serves it, the keeper runs the trial's Job through its candidate route,
/// labelled with the number of the change that placed it. The agent's own
/// 200 lets the callers in, by a change that takes the mark off and nothing
/// else, which Tenir merges alone. An agent placed before this release,
/// with no mark, is not tried and goes on serving.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_of_the_trial_before_it_serves_lets_the_callers_in_by_a_change_tenir_merges_alone() {
    let record = notes_to_place();
    let helper_before = record.platforms[&lab()]
        .agents
        .iter()
        .find(|a| a.workload.to_string() == "growth/release-helper")
        .cloned()
        .unwrap();
    assert!(!helper_before.trying);
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let statuses = notes_tried(&keeper, &door, &tries).await;
    let placed_by = statuses
        .iter()
        .find_map(|s| match s {
            Status::Opened { change, title } if title == "Place growth/notes on lab" => {
                Some(*change)
            }
            _ => None,
        })
        .expect("notes is placed by the change that places an agent");
    let entry = notes_entry(&keeper).unwrap();
    assert!(entry.trying, "{entry:?}");
    assert_eq!(
        notes_callers(&keeper),
        ["pod:tenir-runs-growth/tenir-trial"],
        "no caller but the trial's is let in while it is tried"
    );
    let (job, _) = tries.started.lock().unwrap()[0].clone();
    let labels = job.metadata.labels.clone().unwrap();
    assert_eq!(labels["tenir.dev/declaration"], placed_by.to_string());
    let args = job.spec.unwrap().template.spec.unwrap().containers[0]
        .args
        .clone()
        .unwrap();
    assert!(args[2].contains("/growth/notes/_candidate/"), "{args:?}");
    let said = keeper.agents_said()[&workload("growth/notes")].clone();
    assert!(
        said.starts_with(tenir_keeper::serving_trial::NOT_SERVING)
            && said.contains(
                "it is tried before it serves, at its accepted size of 250m CPU and 512Mi"
            ),
        "{said}"
    );
    // Its 200: the callers are let in, by Tenir alone.
    *tries.seen.lock().unwrap() = Some(started_in(1_300));
    let statuses = tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| !e.trying)
    })
    .await;
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::serving_trial::let_in_title(
            &workload("growth/notes"),
            &lab()
        )]
    );
    let accepted = &main_now(&keeper).workloads[&workload("growth/notes")].workload;
    let entry = notes_entry(&keeper).unwrap();
    assert_eq!(
        entry,
        PlacedAgent {
            placed_at: entry.placed_at,
            ..PlacedAgent::of(&workload("growth/notes"), accepted, None).unwrap()
        }
    );
    assert_eq!(notes_callers(&keeper), ["pod:helpdesk/web"]);
    // From then on it is placed as any other: no trial again.
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    let helper = main_now(&keeper).platforms[&lab()]
        .agents
        .iter()
        .find(|a| a.workload.to_string() == "growth/release-helper")
        .cloned()
        .unwrap();
    assert_eq!(
        helper, helper_before,
        "an agent placed before is left as it was"
    );
}

/// One of the trial's refusals holds the agent placed and not serving: its
/// status and one comment say why, in the refusal's words, and nothing is
/// tried again. The owner's accepted change of its image is placed over the
/// entry, which keeps the mark, after its trial's Job ends, and is tried
/// again; its pass lets the callers in.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_agent_stays_placed_and_not_serving_until_a_new_image_is_placed_over_it_and_tried()
 {
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let statuses = notes_tried(&keeper, &door, &tries).await;
    let placed_by = statuses
        .iter()
        .find_map(|s| match s {
            Status::Opened { change, title } if title == "Place growth/notes on lab" => {
                Some(*change)
            }
            _ => None,
        })
        .unwrap();
    *tries.seen.lock().unwrap() = Some(answered(404, "not found"));
    tick_until(&keeper, &door, 10, |k| {
        k.agents_said()
            .get(&workload("growth/notes"))
            .is_some_and(|s| s.starts_with(tenir_keeper::serving_trial::REFUSED))
    })
    .await;
    let said = keeper.agents_said()[&workload("growth/notes")].clone();
    assert!(said.contains("answered 404"), "{said}");
    // Said once on the change that placed it, since no declaration of it
    // was merged; nothing is tried again, nothing opened.
    let on = tenir_githost::ChangeRef {
        number: placed_by,
        branch: String::new(),
    };
    let comments: Vec<String> = bodies(&keeper, &on)
        .into_iter()
        .filter(|b| b.contains("<!-- tenir:serving-trial refused "))
        .collect();
    assert_eq!(comments.len(), 1, "{comments:#?}");
    assert!(comments[0].contains("Tenir tries it again by itself once a day"));
    assert!(
        comments[0].contains(tenir_keeper::serving_trial::NO_DECLARATION_FOUND),
        "no pull request brought notes' file: the fixture holds it from its first commit"
    );
    assert!(comments[0].contains("answered 404"), "{}", comments[0]);
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(notes_entry(&keeper).unwrap().trying);
    assert_eq!(
        notes_callers(&keeper),
        ["pod:tenir-runs-growth/tenir-trial"]
    );
    assert_eq!(
        bodies(&keeper, &on)
            .iter()
            .filter(|b| b.contains("<!-- tenir:serving-trial refused "))
            .count(),
        1
    );

    // The owner's new image, accepted: placed over the entry, tried again.
    let path = "workloads/growth/notes/workload.yaml";
    let text = String::from_utf8(main_now(&keeper).files[path].clone()).unwrap();
    let new = text.replace("sha256:7a1c3e5f", "sha256:8b1c3e5f");
    assert_ne!(new, text);
    *tries.seen.lock().unwrap() = None;
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(new.into_bytes()))]),
    )
    .await;
    let statuses = tick_until(&keeper, &door, 20, |_| {
        tries.starts.load(std::sync::atomic::Ordering::SeqCst) == 2
    })
    .await;
    assert_eq!(
        opened_titles(&statuses),
        ["Place growth/notes again on lab"]
    );
    assert!(
        tries.ended.lock().unwrap().contains(&placed_by),
        "its trial's Job is ended before the new image is placed over it"
    );
    let entry = notes_entry(&keeper).unwrap();
    assert!(
        entry.trying && entry.image.as_str().contains("sha256:8b1c3e5f"),
        "{entry:?}"
    );
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let statuses = tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| !e.trying)
    })
    .await;
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::serving_trial::let_in_title(
            &workload("growth/notes"),
            &lab()
        )]
    );
}

/// An agent tried before it serves whose file is taken away comes off at
/// once, its entry and everything of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_never_served_comes_off_at_once_when_its_file_is_taken_away() {
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    *tries.seen.lock().unwrap() = Some(answered(500, "boom"));
    tick_until(&keeper, &door, 10, |k| {
        k.agents_said()
            .get(&workload("growth/notes"))
            .is_some_and(|s| s.starts_with(tenir_keeper::serving_trial::REFUSED))
    })
    .await;
    let main = main_now(&keeper);
    let gone: Files = main
        .files
        .keys()
        .filter(|p| p.starts_with("workloads/growth/notes/"))
        .map(|p| (p.clone(), None))
        .collect();
    owner_changes(&keeper.host, gone).await;
    let statuses = tick_until(&keeper, &door, 20, |k| notes_entry(k).is_none()).await;
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::serving_trial::take_off_title(
            &workload("growth/notes"),
            &lab()
        )]
    );
    assert!(
        !main_now(&keeper)
            .files
            .contains_key("platform/lab/apps/growth/notes.yaml")
    );
}

/// A trial that tells nothing is no pass: the keeper tries again at times
/// counted from the merge of the change that placed the entry, and says
/// what the last trial saw and when the next runs. An hour after that merge
/// ops are told, once: also by a keeper that restarted, which counts from
/// the same merge.
#[tokio::test(flavor = "multi_thread")]
async fn a_trial_that_tells_nothing_is_run_again_at_times_counted_from_the_placement() {
    let nothing = tenir_keeper::agent_trial::Seen {
        answers: Vec::new(),
        ended: None,
        error: Some("asking the door: connection refused".into()),
        cut: false,
    };
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    *tries.seen.lock().unwrap() = Some(nothing.clone());
    tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).contains("its first trial before it serves")
    })
    .await;
    let said = said_of_notes(&keeper);
    assert!(said.contains("it told nothing of the image"), "{said}");
    assert!(said.contains("the next runs at "), "{said}");
    assert!(!said.contains("ops are"), "{said}");
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert_eq!(starts(&tries), 1, "no trial before its pause");
    assert!(
        statuses.iter().all(|s| !matches!(s, Status::Idle { .. })),
        "the keeper does not idle while an agent waits for its next trial: {statuses:#?}"
    );
    // A minute on: the second trial runs.
    keeper.move_serving_clock(std::time::Duration::from_secs(90));
    tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).contains("its second trial before it serves")
    })
    .await;
    assert_eq!(starts(&tries), 2);
    assert!(notes_entry(&keeper).unwrap().trying);

    // A keeper that restarts an hour after the placement's merge tries at
    // once, and tells ops, counting from that merge.
    drop(keeper);
    let keeper = reopened(&dir, &door, &tries);
    keeper.move_serving_clock(std::time::Duration::from_secs(61 * 60));
    tick_until(&keeper, &door, 10, |k| said_of_notes(k).contains("ops are")).await;
    let said = said_of_notes(&keeper);
    assert!(
        said.contains("its trials have told nothing since its placement merged at")
            && said.contains("ops are not told (the keeper has no notifier)"),
        "{said}"
    );
    assert_eq!(starts(&tries), 3);
}

/// What the keeper says of growth/notes.
fn said_of_notes(keeper: &DoorKeeper) -> String {
    keeper
        .agents_said()
        .get(&workload("growth/notes"))
        .cloned()
        .unwrap_or_default()
}

fn starts(tries: &Tries) -> usize {
    tries.starts.load(std::sync::atomic::Ordering::SeqCst)
}

/// A keeper over the host that `dir` already holds, as one that restarts:
/// it remembers nothing.
fn reopened(dir: &TempDir, door: &Door, tries: &Arc<Tries>) -> DoorKeeper {
    let mut checks = tenir_keeper::checks::platform::PlatformChecks::new(door.clone());
    checks.attempts = 1;
    checks.pause = std::time::Duration::ZERO;
    let host = LocalHost::open(
        dir.path(),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(lab(), host, source, packs())
        .with_trials(tries.clone())
        .with(tenir_keeper::NoEngine, checks, inputs());
    keeper.driver_pass = std::time::Duration::ZERO;
    keeper
}

/// What a trial's Job saw of a session that never came up: the router's
/// failed resume, past the wakeup probe's time.
fn never_came_up() -> tenir_keeper::agent_trial::Seen {
    let said = "error resuming actor growth/notes--p5a17e4c05a7288ade5f6: the wakeup probe failed";
    tenir_keeper::agent_trial::Seen {
        answers: vec![tenir_keeper::agent_trial::Answer {
            status: 500,
            after_ms: 31_100,
            sent_ms: 0,
            said: said.into(),
            door: None,
            class: tenir_keeper::agent_trial::classify(500, said, None, false),
        }],
        ended: Some(204),
        error: None,
        cut: false,
    }
}

/// A first trial whose session never came up refuses nothing: the image's
/// first pull on a worker can take longer than the probe allows. It is
/// tried again after the pause, and its pass lets the callers in.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_session_that_never_came_up_is_tried_again_and_a_pass_lets_the_callers_in() {
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    *tries.seen.lock().unwrap() = Some(never_came_up());
    tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).contains("its first trial before it serves")
    })
    .await;
    let said = said_of_notes(&keeper);
    assert!(
        said.contains(tenir_keeper::serving_trial::FIRST_NEVER_CAME_UP),
        "{said}"
    );
    assert!(
        !said.starts_with(tenir_keeper::serving_trial::REFUSED),
        "{said}"
    );
    *tries.seen.lock().unwrap() = None;
    keeper.move_serving_clock(std::time::Duration::from_secs(90));
    tick_until(&keeper, &door, 10, |_| starts(&tries) == 2).await;
    *tries.seen.lock().unwrap() = Some(started_in(1_300));
    let statuses = tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| !e.trying)
    })
    .await;
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::serving_trial::let_in_title(
            &workload("growth/notes"),
            &lab()
        )]
    );
}

/// Two trials in a row whose session never came up refuse the image: the
/// words say what holds after an acceptance, with no push to a merged pull
/// request, and they are said on the pull request that brought the agent's
/// file. Ops are told once.
#[tokio::test(flavor = "multi_thread")]
async fn two_sessions_in_a_row_that_never_came_up_refuse_in_words_true_after_an_acceptance() {
    let charter = with_charter(&fixture(), |c| {
        format!("{c}notify:\n  ops: tenir-notify-ops\n")
    });
    let record = with(
        &charter,
        &build(&charter, &["claims/intake", "growth/release-helper"]),
    );
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries).with_notifier(Arc::new(
        tenir_keeper::notify::Notifier {
            webhooks: Box::new(Hook(server.uri())),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        },
    ));
    // The owner's change of notes' file merges before it is placed: that
    // pull request brought the file the agent is placed from.
    let path = "workloads/growth/notes/workload.yaml";
    let text = String::from_utf8(main_now(&keeper).files[path].clone()).unwrap();
    let changed = text.replace("suspendAfter: 10m", "suspendAfter: 9m");
    assert_ne!(changed, text);
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(changed.into_bytes()))]),
    )
    .await;
    let brought = futures_lite_block(keeper.host.all_open_changes()).len();
    assert_eq!(brought, 0);
    notes_tried(&keeper, &door, &tries).await;
    *tries.seen.lock().unwrap() = Some(never_came_up());
    tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).contains("its first trial before it serves")
    })
    .await;
    keeper.move_serving_clock(std::time::Duration::from_secs(90));
    tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).starts_with(tenir_keeper::serving_trial::REFUSED)
    })
    .await;
    assert_eq!(starts(&tries), 2);
    let said = said_of_notes(&keeper);
    assert!(
        said.contains(tenir_keeper::agent_trial::NEVER_CAME_UP),
        "{said}"
    );
    assert!(
        said.contains(
            "it holds its share of the worker pool, and Tenir tries it again by itself at "
        ),
        "{said}"
    );
    // Said on the owner's pull request, which brought the file.
    let owners = tenir_githost::ChangeRef {
        number: 1,
        branch: String::new(),
    };
    let refusals: Vec<String> = bodies(&keeper, &owners)
        .into_iter()
        .filter(|b| b.contains("<!-- tenir:serving-trial refused "))
        .collect();
    assert_eq!(refusals.len(), 1, "{refusals:#?}");
    let refusal = &refusals[0];
    assert!(
        refusal.contains(tenir_keeper::serving_trial::PULL_RULED_OUT),
        "{refusal}"
    );
    assert!(!refusal.contains("push"), "{refusal}");
    assert!(!refusal.contains(tenir_keeper::serving_trial::NO_DECLARATION_FOUND));
    for words in [
        "Meanwhile the agent stays placed and serves nobody",
        "holds its share of the worker pool",
        "Tenir tries it again by itself once a day, next at ",
        "have the change of the workload's file accepted",
        "take the workload's file away",
    ] {
        assert!(refusal.contains(words), "{words:?} in {refusal}");
    }
    // Ops are told once, however many ticks follow.
    ticks_for(&keeper, &door, 3).await;
    let told: Vec<String> = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .filter(|b| b.contains("its trial before it serves refused its image"))
        .collect();
    assert_eq!(told.len(), 1, "{told:#?}");
}

/// A refusal is never for good: the refused agent is tried again by itself
/// a day after its refusal, counted from the refusal its comment records,
/// so a keeper that restarted does the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_agent_is_tried_again_a_day_later_also_after_a_restart() {
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    *tries.seen.lock().unwrap() = Some(answered(404, "not found"));
    tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).starts_with(tenir_keeper::serving_trial::REFUSED)
    })
    .await;
    *tries.seen.lock().unwrap() = None;
    // A keeper that restarts reads the refusal back, and waits its day.
    drop(keeper);
    let keeper = reopened(&dir, &door, &tries);
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(starts(&tries), 1);
    assert!(
        said_of_notes(&keeper).starts_with(tenir_keeper::serving_trial::REFUSED),
        "{}",
        said_of_notes(&keeper)
    );
    keeper.move_serving_clock(std::time::Duration::from_secs(23 * 60 * 60));
    ticks_for(&keeper, &door, 2).await;
    assert_eq!(starts(&tries), 1, "not before the day is out");
    keeper.move_serving_clock(std::time::Duration::from_secs(2 * 60 * 60));
    tick_until(&keeper, &door, 10, |_| starts(&tries) == 2).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let statuses = tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| !e.trying)
    })
    .await;
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::serving_trial::let_in_title(
            &workload("growth/notes"),
            &lab()
        )]
    );
}

/// The change that lets the callers in never merges stale. Opened, and the
/// owner's new image accepted before it merges: Tenir closes it, with its
/// own mark, places the new image over the still marked entry, and tries
/// it; only one change of Tenir's for the agent is open at a time.
#[tokio::test(flavor = "multi_thread")]
async fn a_let_in_opened_before_a_new_image_is_accepted_is_closed_and_the_image_tried() {
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let statuses = tick_until(&keeper, &door, 10, |k| {
        futures_lite_block(k.host.all_open_changes())
            .iter()
            .any(|c| c.title.starts_with("Let the callers of growth/notes"))
    })
    .await;
    let let_in = statuses
        .iter()
        .find_map(|s| match s {
            Status::Opened { change, .. } => Some(*change),
            _ => None,
        })
        .unwrap();
    let path = "workloads/growth/notes/workload.yaml";
    let text = String::from_utf8(main_now(&keeper).files[path].clone()).unwrap();
    let new = text.replace("sha256:7a1c3e5f", "sha256:8b1c3e5f");
    *tries.seen.lock().unwrap() = None;
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(new.into_bytes()))]),
    )
    .await;
    let statuses = tick_until(&keeper, &door, 20, |_| starts(&tries) == 2).await;
    assert_eq!(
        opened_titles(&statuses),
        ["Place growth/notes again on lab"]
    );
    let closed = futures_lite_block(keeper.host.change(&tenir_githost::ChangeRef {
        number: let_in,
        branch: String::new(),
    }));
    assert_eq!(closed.state, tenir_githost::State::Closed);
    assert!(
        bodies(&keeper, &closed.change)
            .iter()
            .any(|b| b.starts_with(tenir_keeper::branch::CLOSED_BY_TENIR)),
        "closed with Tenir's own mark"
    );
    let entry = notes_entry(&keeper).unwrap();
    assert!(entry.trying && entry.image.as_str().contains("sha256:8b1c3e5f"));
}

/// The other order: the owner's new image is accepted while the old one's
/// trial runs. Its pass opens no change that lets the callers in to the
/// old image: the new one is placed over the entry and tried.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_image_accepted_while_the_trial_runs_is_placed_and_tried_before_any_let_in() {
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    let path = "workloads/growth/notes/workload.yaml";
    let text = String::from_utf8(main_now(&keeper).files[path].clone()).unwrap();
    let new = text.replace("sha256:7a1c3e5f", "sha256:8b1c3e5f");
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(new.into_bytes()))]),
    )
    .await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let statuses = tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| e.image.as_str().contains("sha256:8b1c3e5f"))
    })
    .await;
    let titles = opened_titles(&statuses);
    assert!(
        !titles.iter().any(|t| t.starts_with("Let the callers")),
        "{titles:?}"
    );
    assert!(notes_entry(&keeper).unwrap().trying);
}

/// The keeper's real tick takes an agent from its placement with the mark
/// to its trial and to the change that lets its callers in without ever
/// reading as idle between them: on the tick it first sees the door serve
/// the agent, its trial starts only at the next one, and that tick still
/// says the agent waits.
#[tokio::test(flavor = "multi_thread")]
async fn no_tick_reads_as_idle_between_a_placement_with_the_mark_and_its_let_in() {
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    // Up to the placement's merge, as the suite drives it.
    tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| e.trying)
    })
    .await;
    // The door lags one tick, as a real one does, then serves.
    let statuses = keeper_ticks(&keeper, &door, 1, false).await;
    let mut seen = statuses;
    for _ in 0..20 {
        seen.extend(keeper_ticks(&keeper, &door, 1, true).await);
        if notes_entry(&keeper).is_some_and(|e| !e.trying) {
            break;
        }
    }
    assert!(
        notes_entry(&keeper).is_some_and(|e| !e.trying),
        "the callers were not let in: {seen:#?}"
    );
    let idle_before = seen
        .iter()
        .position(
            |s| matches!(s, Status::Opened { title, .. } if title.starts_with("Let the callers")),
        )
        .map(|let_in| {
            seen[..let_in]
                .iter()
                .any(|s| matches!(s, Status::Idle { .. }))
        })
        .expect("the change that lets the callers in was opened");
    assert!(
        !idle_before,
        "a tick read as idle before the trial ran and the callers were let in: {seen:#?}"
    );
    assert_eq!(starts(&tries), 1);
}

/// `n` ticks of `keeper`, with the door serving what main renders when
/// `serving`, and holding nothing of it otherwise.
async fn keeper_ticks(keeper: &DoorKeeper, door: &Door, n: usize, serving: bool) -> Vec<Status> {
    let mut seen = Vec::new();
    for _ in 0..n {
        let main = main_now(keeper);
        if serving {
            door.holding(&routes(&main), &routes(&main));
            door.files_of(&main);
        } else {
            door.holding("routes-before", "routes-before");
        }
        seen.push(keeper.tick().await);
    }
    seen
}

/// An agent with the mark whose placing change the keeper cannot find, as
/// one merged round the gate: it is not tried, and the keeper says so,
/// naming what it looked for, never reads as idle for it, and tells ops
/// once for its run.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_with_the_mark_and_no_placing_change_is_said_never_idle_and_told_to_ops() {
    let charter = with_charter(&fixture(), |c| {
        format!("{c}notify:\n  ops: tenir-notify-ops\n")
    });
    let mut record = with(
        &charter,
        &build(
            &charter,
            &["claims/intake", "growth/notes", "growth/release-helper"],
        ),
    );
    let mut platform = record.platforms[&lab()].clone();
    for agent in &mut platform.agents {
        if agent.workload.to_string() == "growth/notes" {
            agent.trying = true;
        }
    }
    let files =
        tenir_keeper::execute::platform_files(&record, &lab(), &packs(), &platform).unwrap();
    record = with(&record, &files);
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries).with_notifier(Arc::new(
        tenir_keeper::notify::Notifier {
            webhooks: Box::new(Hook(server.uri())),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        },
    ));
    let statuses = ticks_for(&keeper, &door, 4).await;
    assert!(
        statuses.iter().all(|s| !matches!(s, Status::Idle { .. })),
        "{statuses:#?}"
    );
    let said = said_of_notes(&keeper);
    assert!(
        said.contains("Tenir cannot find the change that placed it, a merged pull request from tenir/place/growth/notes-")
            && said.ends_with("; ops are told"),
        "{said}"
    );
    assert_eq!(starts(&tries), 0);
    let told: Vec<String> = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .filter(|b| b.contains("Tenir cannot find the change that placed it"))
        .collect();
    assert_eq!(told.len(), 1, "{told:#?}");
}

/// A change that lets the callers in, which main moved past before it
/// merged, is closed with Tenir's own mark and opened again from main as it
/// is, and that one merges.
#[tokio::test(flavor = "multi_thread")]
async fn a_let_in_that_main_moved_past_is_closed_and_opened_again_from_main() {
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let statuses = tick_until(&keeper, &door, 10, |k| {
        futures_lite_block(k.host.all_open_changes())
            .iter()
            .any(|c| c.title.starts_with("Let the callers of growth/notes"))
    })
    .await;
    let first = statuses
        .iter()
        .find_map(|s| match s {
            Status::Opened { change, title } if title.starts_with("Let the callers") => {
                Some(*change)
            }
            _ => None,
        })
        .unwrap();
    // Main moves past it, by a change of nothing of the agent's.
    owner_changes(
        &keeper.host,
        Files::from([("docs/notes.md".to_owned(), Some(b"moved\n".to_vec()))]),
    )
    .await;
    let statuses = tick_until(&keeper, &door, 10, |k| {
        notes_entry(k).is_some_and(|e| !e.trying)
    })
    .await;
    let closed = futures_lite_block(keeper.host.change(&tenir_githost::ChangeRef {
        number: first,
        branch: String::new(),
    }));
    assert_eq!(closed.state, tenir_githost::State::Closed, "{statuses:#?}");
    assert!(
        bodies(&keeper, &closed.change)
            .iter()
            .any(|b| b.starts_with(tenir_keeper::branch::CLOSED_BY_TENIR)
                && b.contains("main moved past it")),
        "closed with Tenir's own mark"
    );
    let again = statuses
        .iter()
        .find_map(|s| match s {
            Status::Opened { change, title } if title.starts_with("Let the callers") => {
                Some(*change)
            }
            _ => None,
        })
        .expect("opened again from main");
    assert_ne!(again, first);
    let merged = futures_lite_block(keeper.host.change(&tenir_githost::ChangeRef {
        number: again,
        branch: String::new(),
    }));
    assert_eq!(merged.state, tenir_githost::State::Merged);
}

/// The twin of the test before, for an entry placed again over a refused
/// one: from the merge of that placement to the change that lets its
/// callers in, no tick reads as idle, the trial starts on the first tick
/// after the door serves the new file, and no status before it says that
/// the agent is being tried.
#[tokio::test(flavor = "multi_thread")]
async fn no_tick_reads_as_idle_between_an_entry_placed_again_over_a_refused_one_and_its_let_in() {
    use tenir_keeper::serving_trial::{BEING_TRIED, NOT_SERVING};
    let record = notes_to_place();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    *tries.seen.lock().unwrap() = Some(answered(404, "not found"));
    tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).starts_with(tenir_keeper::serving_trial::REFUSED)
    })
    .await;
    // The owner's new image, placed again over the refused entry.
    let path = "workloads/growth/notes/workload.yaml";
    let text = String::from_utf8(main_now(&keeper).files[path].clone()).unwrap();
    let new = text.replace("sha256:7a1c3e5f", "sha256:8b1c3e5f");
    *tries.seen.lock().unwrap() = Some(started_in(900));
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(new.into_bytes()))]),
    )
    .await;
    tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| e.image.as_str().contains("sha256:8b1c3e5f"))
    })
    .await;
    assert_eq!(starts(&tries), 1);
    // The door lags a tick, then serves the new file.
    let mut seen = keeper_ticks(&keeper, &door, 1, false).await;
    let mut started_after = None;
    for n in 1..=20 {
        seen.extend(keeper_ticks(&keeper, &door, 1, true).await);
        if started_after.is_none() && starts(&tries) == 2 {
            started_after = Some(n);
        }
        if notes_entry(&keeper).is_some_and(|e| !e.trying) {
            break;
        }
    }
    assert!(
        notes_entry(&keeper).is_some_and(|e| !e.trying),
        "the callers were not let in: {seen:#?}"
    );
    // Seen served on the first serving tick, tried on the second.
    assert!(
        started_after.is_some_and(|n| n <= 2),
        "{started_after:?}: {seen:#?}"
    );
    let let_in = seen
        .iter()
        .position(
            |s| matches!(s, Status::Opened { title, .. } if title.starts_with("Let the callers")),
        )
        .expect("the change that lets the callers in was opened");
    assert!(
        !seen[..let_in]
            .iter()
            .any(|s| matches!(s, Status::Idle { .. })),
        "a tick read as idle before the callers were let in: {seen:#?}"
    );
    let before_the_trial = &seen[..started_after.unwrap()];
    assert!(
        !before_the_trial
            .iter()
            .any(|s| matches!(s, Status::Materialising { why, .. }
            if why.starts_with(&format!("{NOT_SERVING}: {BEING_TRIED}"))
                || why.contains("it is tried before it serves"))),
        "a status said the agent was being tried before its trial started: {seen:#?}"
    );
}

// A new version of an agent that serves.

/// Every agent of the fixture placed and serving, none with the mark.
fn all_serving() -> Snapshot {
    placed(&["claims/intake", "growth/notes", "growth/release-helper"])
}

/// growth/release-helper's entry on main.
fn helper_entry(keeper: &DoorKeeper) -> PlacedAgent {
    main_now(keeper).platforms[&lab()]
        .agents
        .iter()
        .find(|a| a.workload.to_string() == "growth/release-helper")
        .cloned()
        .unwrap()
}

/// growth/release-helper's file on main, as its ConfigMap holds it.
fn helper_file(keeper: &DoorKeeper) -> tenir_record::agent::AgentFile {
    let main = main_now(keeper);
    tenir_record::agent::AgentFile::read(&agent_file(&main, &workload("growth/release-helper")))
        .unwrap()
}

/// release-helper's file with the image whose digest starts `digest`.
fn helper_image(digest: &'static str) -> impl Fn(&str) -> String {
    move |t: &str| t.replace("sha256:4be1a3c5", &format!("sha256:{digest}"))
}

/// The owner's change of release-helper's file, as `edit` makes it from
/// main's, merges.
async fn owner_edits(keeper: &DoorKeeper, edit: impl Fn(&str) -> String) {
    let path = "workloads/growth/release-helper/workload.yaml";
    let now = edited(&main_now(keeper), edit);
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(now.files[path].clone()))]),
    )
    .await;
}

/// The template of `version` in release-helper's file on main.
fn helper_template(keeper: &DoorKeeper, version: &str) -> String {
    helper_file(keeper)
        .templates
        .iter()
        .find(|t| t.version.as_str() == version)
        .map(|t| t.name.clone())
        .unwrap_or_else(|| panic!("no template of {version}"))
}

/// Whether a status reads as idle.
fn idle(statuses: &[Status]) -> bool {
    statuses.iter().any(|s| matches!(s, Status::Idle { .. }))
}

/// The owner's new image of an agent that serves is placed beside it, as
/// its next version, by a change of the charter's class: new sessions still
/// get the version that serves, and the agent's file names both templates
/// and admits the team's trial account. Once the door serves the file, the
/// keeper tries the next version through its candidate route, as an agent
/// is tried before it first serves; its pass gives it to new sessions, by a
/// change Tenir merges alone, and the version that served stays among the
/// earlier versions, its template in the file, while Agent Substrate holds
/// an actor on it, and is dropped, by a change of Tenir's own, once none is.
/// No tick reads as idle from the new version's placement to its switch,
/// nor while the drop is due. Fails when the new version is swapped in
/// place, when a version serves untried, or when a version is dropped while
/// an actor is on it or while the actors cannot be read.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_is_placed_beside_tried_given_to_new_sessions_and_its_earlier_one_dropped() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let first = helper_entry(&keeper);
    let v1 = first.version_name().unwrap().to_string();
    assert!(
        idle(&ticks_for(&keeper, &door, 2).await),
        "nothing to do before"
    );
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;

    // Beside, then tried.
    let statuses = tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    assert!(!idle(&statuses), "{statuses:#?}");
    let beside = helper_entry(&keeper);
    let next = beside.next.as_deref().expect("placed beside");
    let v2 = next.version_name().unwrap().to_string();
    assert_eq!(v2, "v5ce1a3c5");
    assert_eq!(
        beside.without_next(),
        first,
        "the version that serves stays"
    );
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::materialise::beside_title(
            &workload("growth/release-helper"),
            &lab()
        )]
    );
    let file = helper_file(&keeper);
    assert_eq!(file.settings.new_sessions.as_str(), v1);
    assert_eq!(file.templates.len(), 2);
    assert!(
        file.settings
            .callers
            .iter()
            .any(|c| c.to_string() == "pod:tenir-runs-growth/tenir-trial")
    );
    let (job, _) = tries.started.lock().unwrap()[0].clone();
    let args = job.spec.unwrap().template.spec.unwrap().containers[0]
        .args
        .clone()
        .unwrap();
    assert!(
        args[2].ends_with(&format!("/growth/release-helper/_candidate/{v2}")),
        "{args:?}"
    );
    let said = keeper.agents_said()[&workload("growth/release-helper")].clone();
    assert!(
        said.starts_with(&tenir_keeper::serving_trial::next_not_serving(&v1, &v2))
            && said.contains(tenir_keeper::serving_trial::BEING_TRIED),
        "{said}"
    );

    // Its pass gives it to new sessions; v1 stays while an actor is on it.
    *door.actors.lock().unwrap() = Some(BTreeMap::from([(
        "growth".to_owned(),
        vec![helper_template(&keeper, &v1)],
    )]));
    *tries.seen.lock().unwrap() = Some(started_in(1_100));
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert!(!idle(&statuses), "{statuses:#?}");
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::serving_trial::switch_title(
            &workload("growth/release-helper"),
            &v2,
            &lab()
        )]
    );
    let serving = helper_entry(&keeper);
    assert_eq!(serving.unrecorded(), beside.switched().unwrap().unwrap());
    assert_eq!(
        serving.earlier[0].template.as_deref(),
        Some(helper_template_of(&first, &main_now(&keeper)).as_str()),
        "v1 records the template it served with"
    );
    let file = helper_file(&keeper);
    assert_eq!(file.settings.new_sessions.as_str(), v2);
    assert_eq!(
        file.templates.len(),
        2,
        "v1's template stays for its sessions"
    );
    assert!(
        file.settings
            .callers
            .iter()
            .all(|c| c.to_string() != "pod:tenir-runs-growth/tenir-trial")
    );
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    assert_eq!(helper_entry(&keeper).earlier.len(), 1);
    let said = keeper.agents_said()[&workload("growth/release-helper")].clone();
    assert!(
        said.contains(&format!(
            "{}: {v1} (1 session)",
            tenir_keeper::versions::KEPT
        )),
        "the status says why v1 stays: {said}"
    );

    // The actors cannot be read: nothing is dropped, and it is said.
    *door.actors.lock().unwrap() = None;
    let statuses = ticks_for(&keeper, &door, 2).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    let said = keeper.agents_said()[&workload("growth/release-helper")].clone();
    assert!(
        said.contains("cannot read Agent Substrate's actors"),
        "{said}"
    );

    // No actor left on v1: dropped by Tenir alone.
    *door.actors.lock().unwrap() = Some(BTreeMap::from([(
        "growth".to_owned(),
        vec![helper_template(&keeper, &v2)],
    )]));
    let statuses = tick_until(&keeper, &door, 10, |k| helper_entry(k).earlier.is_empty()).await;
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::versions::drop_title(
            &workload("growth/release-helper"),
            &v1,
            &lab()
        )]
    );
    assert_eq!(helper_file(&keeper).templates.len(), 1);
    assert_eq!(starts(&tries), 1, "tried once");
}

/// A refused next version leaves the version that serves serving and the
/// next one beside it, serving nobody: said in the status and once on the
/// change that placed it. A new accepted image is placed over it and tried
/// at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_new_version_leaves_the_old_one_serving_and_a_new_image_is_placed_over_it() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let first = helper_entry(&keeper);
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    let statuses = tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    let placed_by = statuses
        .iter()
        .find_map(|s| match s {
            Status::Opened { change, .. } => Some(*change),
            _ => None,
        })
        .unwrap();
    *tries.seen.lock().unwrap() = Some(answered(404, "not found"));
    tick_until(&keeper, &door, 10, |k| {
        k.agents_said()
            .get(&workload("growth/release-helper"))
            .is_some_and(|s| s.contains("its trial before it serves refused the image"))
    })
    .await;
    let entry = helper_entry(&keeper);
    assert_eq!(entry.without_next(), first, "the old version serves on");
    assert!(entry.next.is_some(), "the refused one stays beside");
    // Said once, on the owner's pull request that brought the change.
    let said: Vec<(u64, String)> = (1..=placed_by)
        .flat_map(|number| {
            let on = tenir_githost::ChangeRef {
                number,
                branch: String::new(),
            };
            bodies(&keeper, &on)
                .into_iter()
                .filter(|b| b.contains("<!-- tenir:serving-trial refused "))
                .map(move |b| (number, b))
        })
        .collect();
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].0 < placed_by, "on the owner's change: {said:#?}");
    let said: Vec<String> = said.into_iter().map(|(_, b)| b).collect();
    assert!(
        said[0].contains("serves every caller as before"),
        "{}",
        said[0]
    );
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    assert_eq!(starts(&tries), 1);

    // A new image, accepted: placed over the refused one, tried at once.
    *tries.seen.lock().unwrap() = None;
    owner_edits(&keeper, |t| t.replace("sha256:5ce1a3c5", "sha256:6de1a3c5")).await;
    let statuses = tick_until(&keeper, &door, 20, |_| starts(&tries) == 2).await;
    assert_eq!(
        opened_titles(&statuses),
        [tenir_keeper::materialise::beside_title(
            &workload("growth/release-helper"),
            &lab()
        )]
    );
    assert!(tries.ended.lock().unwrap().contains(&placed_by));
    let entry = helper_entry(&keeper);
    assert_eq!(entry.without_next(), first);
    assert_eq!(
        entry
            .next
            .as_deref()
            .unwrap()
            .version_name()
            .unwrap()
            .as_str(),
        "v6de1a3c5"
    );
}

/// After a switch, the owner accepting the previous form again, while a
/// session is still on it, makes it the version new sessions get again, in
/// one change of Tenir's, with no new trial: it served.
#[tokio::test(flavor = "multi_thread")]
async fn going_back_to_a_form_still_live_needs_no_trial() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let first = helper_entry(&keeper);
    let v1 = first.version_name().unwrap().to_string();
    *door.actors.lock().unwrap() = Some(BTreeMap::new());
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *door.actors.lock().unwrap() = Some(BTreeMap::from([(
        "growth".to_owned(),
        vec![helper_template(&keeper, &v1)],
    )]));
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    owner_edits(&keeper, |t| t.replace("sha256:5ce1a3c5", "sha256:4be1a3c5")).await;
    let statuses = tick_until(&keeper, &door, 20, |k| {
        helper_entry(k).version_name().unwrap().as_str() == v1
    })
    .await;
    assert_eq!(
        opened_titles(&statuses),
        [format!(
            "Give new sessions of growth/release-helper its version {v1} again on lab"
        )]
    );
    let back = helper_entry(&keeper);
    assert_eq!(
        back.without_next(),
        PlacedAgent {
            earlier: back.earlier.clone(),
            ..first
        }
    );
    assert_eq!(
        back.earlier
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["v5ce1a3c5"]
    );
    assert_eq!(helper_file(&keeper).settings.new_sessions.as_str(), v1);
    assert_eq!(starts(&tries), 1, "no new trial");
}

/// A resize inside the allocation is a version that differs only in its
/// limits: it keeps the image, gets a name of its own, and goes through the
/// same flow.
#[tokio::test(flavor = "multi_thread")]
async fn a_resize_is_a_new_version_of_its_own_name_through_the_same_flow() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let first = helper_entry(&keeper);
    *door.actors.lock().unwrap() = Some(BTreeMap::new());
    owner_edits(&keeper, |t| t.replace("memory: 1Gi", "memory: 2Gi")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    let next = helper_entry(&keeper).next.unwrap();
    let name = next.version_name().unwrap();
    assert!(name.as_str().starts_with("v4be1a3c5-"), "{name}");
    assert_eq!(next.image, first.image);
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    let serving = helper_entry(&keeper);
    assert_eq!(serving.version_name().unwrap(), name);
    assert_eq!(serving.allocation.memory.as_str(), "2Gi");
}

/// A keeper that restarts while a next version's trial runs goes on from
/// the record: it starts no second trial, reads the one that runs, and gives
/// the version to new sessions once it passes.
#[tokio::test(flavor = "multi_thread")]
async fn a_keeper_restarted_mid_flow_goes_on_from_the_record() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    drop(keeper);
    let keeper = reopened(&dir, &door, &tries);
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(!idle(&statuses), "{statuses:#?}");
    assert_eq!(
        starts(&tries),
        1,
        "the trial that runs is read, not run again"
    );
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(
        helper_entry(&keeper).version_name().unwrap().as_str(),
        "v5ce1a3c5"
    );
}

/// A new version of an agent that serves per tenant keeps its `per`, and
/// the session driver answers 400 to a per-tenant agent's request that
/// names a session: so its trial's Job names none (`--per-tenant`), and
/// the trial account is its own tenant on the candidate route. Its pass
/// gives the version to new sessions. Fails when the Job names a session
/// for such an agent, which would tell nothing for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_of_an_agent_that_serves_per_tenant_is_tried_as_its_own_tenant() {
    let base = edited(&fixture(), |t| t.replace("per: session", "per: tenant"));
    let record = with(
        &base,
        &build(
            &base,
            &["claims/intake", "growth/notes", "growth/release-helper"],
        ),
    );
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    assert_eq!(
        helper_entry(&keeper).serve.per,
        tenir_record::agent::Per::Tenant
    );
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    assert_eq!(
        helper_file(&keeper).settings.per,
        tenir_record::agent::Per::Tenant,
        "the file keeps the agent's per while a version is beside"
    );
    let (job, _) = tries.started.lock().unwrap()[0].clone();
    let args = job.spec.unwrap().template.spec.unwrap().containers[0]
        .args
        .clone()
        .unwrap();
    assert_eq!(
        args.last().map(String::as_str),
        Some(tenir_packs::render::session_driver::TRIAL_PER_TENANT),
        "{args:?}"
    );
    assert_eq!(args.len(), 8, "{args:?}");
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(
        helper_entry(&keeper).version_name().unwrap().as_str(),
        "v5ce1a3c5"
    );
}

/// growth/notes' entry on main.
fn notes_on(keeper: &DoorKeeper) -> PlacedAgent {
    notes_entry(keeper).unwrap()
}

/// The owner's change of notes' file, as `edit` makes it from main's,
/// merges.
async fn owner_edits_notes(keeper: &DoorKeeper, edit: impl Fn(&str) -> String) {
    let path = "workloads/growth/notes/workload.yaml";
    let text = String::from_utf8(main_now(keeper).files[path].clone()).unwrap();
    let changed = edit(&text);
    assert_ne!(changed, text);
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(changed.into_bytes()))]),
    )
    .await;
}

/// The comments that say a version is held back, on every pull request.
fn held_comments(keeper: &DoorKeeper) -> Vec<String> {
    let mut found = Vec::new();
    for number in 1.. {
        let change = tenir_githost::ChangeRef {
            number,
            branch: String::new(),
        };
        let Ok(comments) = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(keeper.host.comments(&change))
        }) else {
            break;
        };
        found.extend(
            comments
                .into_iter()
                .map(|c| c.body)
                .filter(|b| b.contains("<!-- tenir:version-held ")),
        );
    }
    found
}

/// A version marked "move everyone" whose trial passed is not given to new
/// sessions while an earlier version that keeps other directories is live:
/// the agent's file could not hold both. The keeper says why in the
/// agent's status, with the sessions on that version, and once on the pull
/// request that brought the change, and reads as idle on no tick
/// meanwhile; another agent's new version goes through all the same. Once
/// no session is left on the earlier version, Tenir drops it and makes the
/// marked version the one new sessions get. Fails when the switch is
/// rendered regardless, which made the whole tick fail on every tick.
#[tokio::test(flavor = "multi_thread")]
async fn a_switch_to_a_marked_version_waits_while_an_earlier_one_keeps_other_directories() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let v1 = helper_entry(&keeper).version_name().unwrap().to_string();
    let t1 = helper_template(&keeper, &v1);
    *door.actors.lock().unwrap() = Some(BTreeMap::from([("growth".to_owned(), vec![t1])]));
    // v2 keeps /cache, and serves; v1 stays for its session.
    owner_edits(&keeper, |t| t.replace("files: [/data]", "files: [/cache]")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(helper_entry(&keeper).earlier.len(), 1);
    // v3 keeps /cache too and is marked: placed beside, tried, held.
    *tries.seen.lock().unwrap() = None;
    owner_edits(&keeper, |t| {
        t.replace("cpu: 500m", "cpu: 400m")
            .replace("  per: session\n", "  per: session\n  moveEveryone: true\n")
    })
    .await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 2).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let statuses = ticks_for(&keeper, &door, 4).await;
    assert!(!idle(&statuses), "{statuses:#?}");
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    let held = helper_entry(&keeper);
    assert!(held.next.is_some(), "not switched");
    let said = keeper.agents_said()[&workload("growth/release-helper")].clone();
    assert!(
        said.contains("Tenir does not give it to new sessions yet")
            && said.contains(&format!("{v1}, which keeps /data (1 sessions on it)"))
            && said.contains("Accept the change without moveEveryone")
            && said.contains(&format!("wait until the last session of {v1} ends")),
        "{said}"
    );
    assert_eq!(held_comments(&keeper).len(), 1, "said once");

    // Another agent's new version goes through meanwhile.
    owner_edits_notes(&keeper, |t| t.replace("sha256:7a1c3e5f", "sha256:8b1c3e5f")).await;
    tick_until(&keeper, &door, 30, |k| {
        notes_on(k).image.as_str().contains("sha256:8b1c3e5f") && notes_on(k).next.is_none()
    })
    .await;
    assert!(helper_entry(&keeper).next.is_some(), "still held");
    assert_eq!(held_comments(&keeper).len(), 1, "still said once");

    // v1's last session ends: dropped, then the switch.
    *door.actors.lock().unwrap() = Some(BTreeMap::new());
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    let titles = opened_titles(&statuses);
    let at = |title: String| titles.iter().position(|t| *t == title);
    let dropped = at(tenir_keeper::versions::drop_title(
        &workload("growth/release-helper"),
        &v1,
        &lab(),
    ));
    let switched = titles
        .iter()
        .position(|t| t.starts_with("Give new sessions of growth/release-helper"));
    assert!(
        dropped.is_some() && switched.is_some() && dropped < switched,
        "v1 is dropped before the switch: {titles:?}"
    );
    let serving = helper_entry(&keeper);
    assert!(serving.serve.move_everyone);
    assert!(serving.earlier.iter().all(|e| e.name.as_str() != v1));
}

/// A new version that keeps other directories than the version that
/// serves, which is marked "move everyone", is not placed beside it: the
/// agent's file could not hold both. The keeper says why and the ways on in
/// the agent's status and once on the pull request that brought the
/// change, and reads as idle on no tick. Fails when it is placed, which the
/// renderer refuses with the bare words of its rule.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_beside_a_marked_one_that_keeps_other_directories_is_held_and_said() {
    let base = edited(&fixture(), |t| {
        t.replace("  per: session\n", "  per: session\n  moveEveryone: true\n")
    });
    let record = with(
        &base,
        &build(
            &base,
            &["claims/intake", "growth/notes", "growth/release-helper"],
        ),
    );
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    assert!(helper_entry(&keeper).serve.move_everyone);
    owner_edits(&keeper, |t| {
        t.replace("files: [/data]", "files: [/cache]")
            .replace("  moveEveryone: true\n", "")
    })
    .await;
    let statuses = ticks_for(&keeper, &door, 4).await;
    assert!(!idle(&statuses), "{statuses:#?}");
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    assert!(helper_entry(&keeper).next.is_none());
    let said = keeper.agents_said()[&workload("growth/release-helper")].clone();
    assert!(
        said.starts_with(tenir_keeper::materialise::HELD)
            && said.contains("which keeps /cache")
            && said.contains("without moveEveryone, which Tenir places again at once"),
        "{said}"
    );
    assert_eq!(
        held_comments(&keeper).len(),
        1,
        "said once: {:?}",
        held_comments(&keeper)
    );
    assert_eq!(starts(&tries), 0, "nothing tried");
}

/// The template `entry`'s own version renders with `record`'s charter.
fn helper_template_of(entry: &PlacedAgent, record: &Snapshot) -> String {
    tenir_keeper::materialise::serving_template(entry, &record.charters[&lab()]).unwrap()
}

/// The ops' change of the model credential's variable merges.
async fn credential_env_changes(keeper: &DoorKeeper) {
    let path = "charter/lab.yaml";
    let text = String::from_utf8(main_now(keeper).files[path].clone()).unwrap();
    let changed = text.replace("env: OPENAI_API_KEY", "env: LLM_API_KEY");
    assert_ne!(changed, text);
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(changed.into_bytes()))]),
    )
    .await;
}

/// release-helper switched from v1 to a new image, a session left on v1's
/// template: the keeper and its record, ready for a charter change.
async fn switched_with_a_session_on_v1(
    keeper: &DoorKeeper,
    door: &Door,
    tries: &Tries,
) -> (String, String) {
    let v1 = helper_entry(keeper).version_name().unwrap().to_string();
    let t1 = helper_template(keeper, &v1);
    *door.actors.lock().unwrap() = Some(BTreeMap::from([("growth".to_owned(), vec![t1.clone()])]));
    owner_edits(keeper, helper_image("5ce1a3c5")).await;
    tick_until(keeper, door, 20, |_| starts(tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(keeper, door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(
        helper_entry(keeper).earlier[0].template.as_deref(),
        Some(t1.as_str())
    );
    (v1, t1)
}

/// A charter change of the model credential's variable renders v1's
/// fields as another template; the session on v1 stays on the template it
/// started on, which v1 recorded when it stopped serving new sessions. The
/// keeper looks for actors on that name, finds the session, and keeps v1.
/// Fails when the keeper looks for actors on what the charter renders
/// today, which no actor is on, and drops a version a session is on.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_with_a_session_on_it_is_kept_after_a_charter_change() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let (v1, t1) = switched_with_a_session_on_v1(&keeper, &door, &tries).await;
    credential_env_changes(&keeper).await;
    let mut entry = helper_entry(&keeper);
    entry.earlier.clear();
    assert_ne!(
        tenir_keeper::materialise::serving_template(
            &PlacedAgent {
                version: Some(tenir_record::Name::new(v1.clone()).unwrap()),
                ..PlacedAgent::of(
                    &workload("growth/release-helper"),
                    &record.workloads[&workload("growth/release-helper")].workload,
                    None
                )
                .unwrap()
            },
            &main_now(&keeper).charters[&lab()]
        ),
        Some(t1.clone()),
        "the charter now renders v1's fields as another template"
    );
    let statuses = ticks_for(&keeper, &door, 4).await;
    let drop = tenir_keeper::versions::drop_title(&workload("growth/release-helper"), &v1, &lab());
    assert!(!opened_titles(&statuses).contains(&drop), "{statuses:#?}");
    assert_eq!(helper_entry(&keeper).earlier.len(), 1, "v1 is kept");
}

/// After a charter change of the model credential's variable, the form of
/// v1 renders another template than the one v1 served with: accepting it
/// again is no going back, but a new version, placed beside and tried like
/// any other. Fails when going back serves new sessions a template that
/// never served.
#[tokio::test(flavor = "multi_thread")]
async fn going_back_to_a_form_the_charter_now_renders_otherwise_is_a_new_version() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let (v1, _) = switched_with_a_session_on_v1(&keeper, &door, &tries).await;
    credential_env_changes(&keeper).await;
    *tries.seen.lock().unwrap() = None;
    owner_edits(&keeper, |t| t.replace("sha256:5ce1a3c5", "sha256:4be1a3c5")).await;
    let statuses = tick_until(&keeper, &door, 20, |_| starts(&tries) == 2).await;
    // The charter change here comes round the renderer, so the keeper also
    // opens its decision about the generated files; the agent's own change
    // is the one that counts.
    let titles: Vec<String> = opened_titles(&statuses)
        .into_iter()
        .filter(|t| t.starts_with("Place ") || t.starts_with("Give "))
        .collect();
    assert_eq!(
        titles,
        [tenir_keeper::materialise::beside_title(
            &workload("growth/release-helper"),
            &lab()
        )],
        "placed beside and tried, not served again at once"
    );
    let next = helper_entry(&keeper).next.unwrap();
    assert_ne!(
        next.version_name().unwrap().as_str(),
        v1,
        "a name of its own"
    );
}

/// A trial runner that records which images it was asked to wrap, and wraps
/// none.
#[derive(Default)]
struct WrapsSeen(std::sync::Mutex<Vec<String>>);

impl Trials for WrapsSeen {
    fn wrap<'a>(
        &'a self,
        key: &'a str,
        _image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Wrap> + Send + 'a>> {
        self.0.lock().unwrap().push(key.to_owned());
        Box::pin(async { Wrap::Failed("its image cannot be wrapped: no such manifest".into()) })
    }

    fn clean_wrap<'a>(&'a self, _key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn advance<'a>(
        &'a self,
        _declaration: &'a Declaration,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Progress> + Send + 'a>> {
        Box::pin(async { Progress::Running })
    }

    fn clean<'a>(
        &'a self,
        _declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

/// An accepted new version that reaches a model credential the charter no
/// longer defines cannot be rendered beside the version that serves; main,
/// which does not hold it, renders. The failure is that agent's alone: it
/// is said as its placement's, and an agent later in the record's order is
/// still placed, and a task still asked to be wrapped. Fails when the
/// failure is taken for a placed agent that no longer renders, which made
/// every later agent and task wait.
#[tokio::test]
async fn a_new_version_that_cannot_be_rendered_beside_is_that_agent_s_failure_alone() {
    let base = a_task_beside_a_placed_agent();
    let base = with(
        &base,
        &build(&base, &["claims/intake", "growth/release-helper"]),
    );
    let notes =
        String::from_utf8(base.files["workloads/growth/notes/workload.yaml"].clone()).unwrap();
    let wiki = notes.replace("sha256:7a1c3e5f", "sha256:9c1c3e5f");
    let record = with(
        &base,
        &Files::from([
            ("workloads/growth/notes/workload.yaml".to_owned(), None),
            (
                "workloads/growth/wiki/workload.yaml".to_owned(),
                Some(wiki.into_bytes()),
            ),
        ]),
    );
    let record = edited(&record, |t| {
        t.replace("sha256:4be1a3c5", "sha256:5ce1a3c5")
            .replace("model: growth-openai", "model: growth-gone")
    });
    let dir = TempDir::new().unwrap();
    let host = host(&dir, &record);
    let packs = packs();
    let planned = plan(&record, &lab(), &packs, &inputs());
    let pending = pending(&record, &lab(), &planned);
    let mut said = BTreeMap::new();
    let wraps = WrapsSeen::default();
    let status = materialise(
        &host,
        &wraps,
        &record,
        &lab(),
        &record.platforms[&lab()],
        &packs,
        "tenir/",
        &Closed::default(),
        &pending,
        &mut said,
    )
    .await
    .unwrap();
    let own = said
        .get(&workload("growth/release-helper"))
        .unwrap_or_else(|| panic!("{status:?} {said:#?}"));
    assert!(
        own.starts_with("its placement cannot be rendered") && own.contains("growth-gone"),
        "{own}"
    );
    assert!(
        matches!(&status, Some(Status::Opened { title, .. }) if title == "Place growth/wiki on lab"),
        "an agent later in the order is placed: {status:?} {said:?}"
    );
    // The task after it in the record's order was asked to be wrapped.
    assert_eq!(*wraps.0.lock().unwrap(), ["growth.triage"]);
}

/// The owner's pull request that changed release-helper, by its title.
async fn owner_change_ref(keeper: &DoorKeeper) -> tenir_githost::ChangeRef {
    for number in 1.. {
        let change = tenir_githost::ChangeRef {
            number,
            branch: String::new(),
        };
        let status = keeper.host.change(&change).await.unwrap();
        if status.title == "Change release-helper" {
            return change;
        }
    }
    unreachable!()
}

/// When the comments of the pull request that brought a held change cannot
/// be read, Tenir posts nothing: it cannot tell whether it said the hold
/// already. Once they can be read it says it once, and from then on reads
/// them no more for that hold. Fails when a failed read is taken for no
/// comment, which posted the hold again on every tick.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_is_said_once_and_never_when_the_comments_cannot_be_read() {
    let base = edited(&fixture(), |t| {
        t.replace("  per: session\n", "  per: session\n  moveEveryone: true\n")
    });
    let record = with(
        &base,
        &build(
            &base,
            &["claims/intake", "growth/notes", "growth/release-helper"],
        ),
    );
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    owner_edits(&keeper, |t| {
        t.replace("files: [/data]", "files: [/cache]")
            .replace("  moveEveryone: true\n", "")
    })
    .await;
    let owners = owner_change_ref(&keeper).await;
    keeper.host.refuse_reading_comments(&owners, true);
    ticks_for(&keeper, &door, 3).await;
    keeper.host.refuse_reading_comments(&owners, false);
    let said = |keeper: &DoorKeeper| {
        bodies(keeper, &owners)
            .into_iter()
            .filter(|b| b.contains("<!-- tenir:version-held "))
            .count()
    };
    assert_eq!(said(&keeper), 0, "nothing posted while unread");
    ticks_for(&keeper, &door, 2).await;
    assert_eq!(said(&keeper), 1, "said once");
    let reads = keeper.host.comments_read(&owners);
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(said(&keeper), 1, "still once");
    assert_eq!(
        keeper.host.comments_read(&owners),
        reads + 1,
        "read no more for the hold, the test's own read aside"
    );
}

/// A trial's pass counts for the template it ran on. Between the pass of a
/// next version and the merge of its switch, a charter change of the model
/// credential's variable renders that version as another template, which
/// was never tried: the switch made on the old charter is closed, since
/// main moved past it, and the keeper tries the version again before it
/// gives it to new sessions. Fails when the pass is taken for the new
/// template too.
#[tokio::test(flavor = "multi_thread")]
async fn a_charter_change_between_the_pass_and_the_switch_tries_the_version_again() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    // Up to the switch's change, opened and not merged.
    let switch = tenir_keeper::serving_trial::switch_title(
        &workload("growth/release-helper"),
        "v5ce1a3c5",
        &lab(),
    );
    let mut opened = false;
    for _ in 0..20 {
        let statuses = ticks_for(&keeper, &door, 1).await;
        if opened_titles(&statuses).contains(&switch) {
            opened = true;
            break;
        }
    }
    assert!(opened, "the switch's change opened");
    assert!(helper_entry(&keeper).next.is_some(), "not merged yet");
    credential_env_changes(&keeper).await;
    tick_until(&keeper, &door, 30, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(starts(&tries), 2, "tried again before the switch");
}

/// The scenario growth/notes is proven with in these tests: one request,
/// five runs of which four must pass (its workload's `pass: 4 of 5`).
const NOTES_SCENARIO: &str = "kind: Scenario\nversion: v1alpha1\ngoal: Keep a note\nrequest: { method: POST, path: /notes, body: '{\"text\":\"hi\"}' }\ncheck: { answer: { status: 201, body: '\"id\"' } }\n";

/// `record` with growth/notes' scenario, and release-helper's taken away,
/// so that notes' proof is the only one.
fn with_notes_scenario(record: &Snapshot) -> Snapshot {
    with(
        record,
        &Files::from([
            (
                "workloads/growth/notes/scenarios/keep-a-note/scenario.yaml".to_owned(),
                Some(NOTES_SCENARIO.as_bytes().to_vec()),
            ),
            (
                "workloads/growth/release-helper/scenarios/remember/scenario.yaml".to_owned(),
                None,
            ),
        ]),
    )
}

/// Trials that run agents' proofs.
fn proving_tries() -> Arc<Tries> {
    let tries = Tries::default();
    tries
        .proving
        .store(true, std::sync::atomic::Ordering::SeqCst);
    Arc::new(tries)
}

/// What a proof's Job saw: the scenario's runs, one letter each, and the
/// resume check's time, or why it measured none.
fn proved(runs: &str, resume: Result<u64, &str>) -> tenir_keeper::agent_proof::Seen {
    proved_named("keep-a-note", runs, resume)
}

/// The same, for the scenario `name`.
fn proved_named(
    name: &str,
    runs: &str,
    resume: Result<u64, &str>,
) -> tenir_keeper::agent_proof::Seen {
    use tenir_keeper::agent_proof::{ResumeSeen, RunWhy, ScenarioSeen, Seen};
    Seen {
        scenarios: vec![ScenarioSeen {
            name: name.into(),
            runs: runs.into(),
            why: runs
                .chars()
                .enumerate()
                .filter(|(_, c)| *c != 'p')
                .map(|(i, c)| RunWhy {
                    run: i as u32 + 1,
                    step: 1,
                    why: if c == 'f' {
                        "POST /notes answered 500, and the scenario wants 201: boom".into()
                    } else {
                        tenir_keeper::agent_proof::NO_SUSPEND.into()
                    },
                })
                .collect(),
        }],
        resume: Some(match resume {
            Ok(ms) => ResumeSeen {
                ms: Some(ms),
                status: Some(200),
                why: None,
            },
            Err(why) => ResumeSeen {
                why: Some(why.into()),
                ..ResumeSeen::default()
            },
        }),
        ..Seen::default()
    }
}

/// What the keeper's last views say of growth/notes: its state and why.
fn notes_view(keeper: &DoorKeeper) -> (tenir_keeper::state::WorkloadState, String) {
    let view = keeper
        .last_views()
        .expect("the tick's views")
        .workloads
        .into_iter()
        .find(|v| v.workload == "growth/notes")
        .expect("notes has a view");
    (view.state, view.because)
}

fn proof_starts(tries: &Tries) -> usize {
    tries.proof_starts.load(std::sync::atomic::Ordering::SeqCst)
}

/// growth/notes' proof entries on main now.
fn notes_proofs(keeper: &DoorKeeper) -> Vec<ChangelogEntry> {
    main_now(keeper)
        .changelog
        .iter()
        .filter(|((_, id), _)| id.as_str().starts_with("prove-growth-notes-"))
        .map(|(_, e)| e.clone())
        .collect()
}

/// notes, with its scenario, placed with the mark, tried, and let in: the
/// keeper, and the statuses from its trial's pass on.
async fn notes_let_in(keeper: &DoorKeeper, door: &Door, tries: &Tries) -> Vec<Status> {
    notes_tried(keeper, door, tries).await;
    assert_eq!(proof_starts(tries), 0, "no proof while it is tried");
    *tries.seen.lock().unwrap() = Some(started_in(1_300));
    tick_until(keeper, door, 20, |k| {
        notes_entry(k).is_some_and(|e| !e.trying)
    })
    .await
}

/// After its callers are let in, an agent's scenarios prove it: one Job, as
/// the team's scenario account, through the candidate route of the version
/// that serves, with the scenario's five runs and the resume check in its
/// plan. No tick reads as idle while it runs. Its pass is a changelog entry
/// that Tenir opens and merges alone, which the gate passes, and the agent
/// is kept. A later tick runs no proof again.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_s_scenarios_prove_it_after_its_callers_are_let_in_and_it_is_kept() {
    let record = with_notes_scenario(&notes_to_place());
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_let_in(&keeper, &door, &tries).await;
    let statuses = tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    assert!(
        !statuses.iter().any(|s| matches!(s, Status::Idle { .. })),
        "{statuses:#?}"
    );
    let entry = notes_entry(&keeper).unwrap();
    let version = tenir_packs::render::version_name(&entry.image).unwrap();
    let (job, _) = tries.proofs.lock().unwrap()[0].clone();
    let pod = job.spec.clone().unwrap().template.spec.unwrap();
    assert_eq!(pod.service_account_name.as_deref(), Some("tenir-scenario"));
    let args = pod.containers[0].args.clone().unwrap();
    assert!(
        args[2].ends_with(&format!("/growth/notes/_candidate/{version}")),
        "{args:?}"
    );
    let plan: tenir_keeper::agent_proof::Plan = serde_json::from_str(&args[4]).unwrap();
    assert_eq!(plan.scenarios.len(), 1);
    assert_eq!((plan.scenarios[0].runs, plan.scenarios[0].required), (5, 4));
    assert_eq!(plan.resume.as_ref().unwrap().within_ms, 5_000);
    assert_eq!(plan.sessions(), 6);
    // While it runs: proving, never idle, and said.
    for status in ticks_for(&keeper, &door, 3).await {
        assert!(matches!(status, Status::Proving { .. }), "{status:?}");
    }
    assert!(
        said_of_notes(&keeper).contains(tenir_keeper::proving::PROVING),
        "{}",
        said_of_notes(&keeper)
    );
    assert_eq!(
        notes_view(&keeper).0,
        tenir_keeper::state::WorkloadState::Unmet
    );
    // Four of five pass, and its resume is within its time: kept.
    prove_as(&tries, "notes", Some(proved("ppppf", Ok(1_900))));
    let title = "growth/notes passes its scenarios on lab";
    let open = |k: &DoorKeeper| {
        futures_lite_block(k.host.all_open_changes())
            .into_iter()
            .find(|c| c.title == title)
    };
    let statuses = tick_until(&keeper, &door, 10, |k| open(k).is_some()).await;
    assert_eq!(opened_titles(&statuses), [title]);
    // The gate, as `tenir verify` runs it on Tenir's change.
    let change = open(&keeper).unwrap();
    let report = tenir_packs::gate::judge(
        keeper.host.repository(),
        &change.base.0,
        &change.head.0,
        tenir_packs::gate::Asked {
            actor: "tenir[bot]",
            pushers: Some(&["tenir[bot]".to_owned()]),
            approvals: &[],
            now: Timestamp::parse("2026-12-15T09:00:00Z").unwrap(),
        },
        &packs(),
        &|_, _| Vec::new(),
    )
    .unwrap();
    assert!(report.passed, "{}", report.to_text());
    tick_until(&keeper, &door, 10, |k| !notes_proofs(k).is_empty()).await;
    let proofs = notes_proofs(&keeper);
    assert_eq!(proofs.len(), 1);
    assert_eq!(proofs[0].outcome, Some(Outcome::Done));
    assert_eq!(
        proofs[0].steps.len(),
        2,
        "the scenario and the resume check"
    );
    assert_eq!(proofs[0].steps[0].checks.len(), 5);
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(
        matches!(statuses.last(), Some(Status::Idle { .. })),
        "{statuses:#?}"
    );
    let (state, because) = notes_view(&keeper);
    assert_eq!(state, tenir_keeper::state::WorkloadState::Kept, "{because}");
    assert!(
        because.contains(tenir_keeper::agent_proof::PASSED)
            && because.contains("keep-a-note: 4 of 5 runs passed, 4 needed")
            && because.contains("resume: its ready path answered 1.9 s after a suspend, within its resumeWithin of 5.0 s"),
        "{because}"
    );
    assert_eq!(proof_starts(&tries), 1, "no proof again");
    assert!(tries.proofs.lock().unwrap().is_empty(), "its Job is gone");
}

/// A run that fails below the required share leaves the agent unmet: the
/// entry says which run and why, Tenir merges it alone, the team is told,
/// and no decision is opened.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_below_the_required_share_leaves_the_agent_unmet_and_tells_the_team() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let charter = with_charter(&notes_to_place(), |c| {
        format!("{c}notify:\n  teams:\n    growth: tenir-notify-growth\n")
    });
    let record = with_notes_scenario(&charter);
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries).with_notifier(Arc::new(
        tenir_keeper::notify::Notifier {
            webhooks: Box::new(Hook(server.uri())),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        },
    ));
    notes_let_in(&keeper, &door, &tries).await;
    tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    let before = posts(&server).await;
    prove_as(&tries, "notes", Some(proved("pppff", Ok(1_900))));
    let statuses = tick_until(&keeper, &door, 10, |k| !notes_proofs(k).is_empty()).await;
    assert_eq!(
        opened_titles(&statuses),
        ["growth/notes fails its scenarios on lab"]
    );
    let proof = &notes_proofs(&keeper)[0];
    assert_eq!(proof.outcome, Some(Outcome::Failed));
    ticks_for(&keeper, &door, 2).await;
    let (state, because) = notes_view(&keeper);
    assert_eq!(
        state,
        tenir_keeper::state::WorkloadState::Unmet,
        "{because}"
    );
    assert!(
        because.contains(tenir_keeper::agent_proof::FAILED)
            && because.contains("keep-a-note: 3 of 5 runs passed, 4 needed")
            && because.contains("POST /notes answered 500, and the scenario wants 201"),
        "{because}"
    );
    let told: Vec<String> = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .skip(before)
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("growth/notes is unmet: its scenarios failed at"),
        "{told:?}"
    );
    assert!(
        !main_now(&keeper)
            .decisions
            .values()
            .any(|d| d.about == Some(workload("growth/notes"))),
        "no decision is opened"
    );
    assert_eq!(proof_starts(&tries), 1);
}

/// A run whose suspend got 501, a door that does not suspend a session
/// yet, tells nothing: a proof whose runs could still make up the share
/// either way writes no entry, says why, and runs again after its pause;
/// meanwhile the keeper reads idle. A resume check that measured nothing does
/// not make the agent unmet.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_suspend_got_501_tells_nothing_and_the_proof_runs_again_after_its_pause() {
    let record = with_notes_scenario(&notes_to_place());
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_let_in(&keeper, &door, &tries).await;
    tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    prove_as(
        &tries,
        "notes",
        Some(proved("pppnn", Err(tenir_keeper::agent_proof::NO_SUSPEND))),
    );
    let statuses = tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).contains(tenir_keeper::proving::TOLD_NOTHING)
    })
    .await;
    assert!(notes_proofs(&keeper).is_empty());
    let said = said_of_notes(&keeper);
    assert!(
        said.contains("keep-a-note: 3 of 5 runs passed and 2 told nothing, 4 needed")
            && said.contains(tenir_keeper::agent_proof::NO_SUSPEND)
            && said.contains("the next runs at"),
        "{said}"
    );
    let _ = statuses;
    let paused = ticks_for(&keeper, &door, 3).await;
    assert!(
        matches!(paused.last(), Some(Status::Idle { .. })),
        "{paused:#?}"
    );
    assert_eq!(proof_starts(&tries), 1, "not again before its pause");
    // After its pause, it runs again, with sessions of new names; this
    // time it passes, with its resume not measured.
    prove_as(&tries, "notes", None);
    keeper.move_serving_clock(std::time::Duration::from_secs(3 * 60));
    tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 2).await;
    prove_as(
        &tries,
        "notes",
        Some(proved("ppppp", Err(tenir_keeper::agent_proof::NO_SUSPEND))),
    );
    tick_until(&keeper, &door, 10, |k| !notes_proofs(k).is_empty()).await;
    ticks_for(&keeper, &door, 2).await;
    let (state, because) = notes_view(&keeper);
    assert_eq!(state, tenir_keeper::state::WorkloadState::Kept, "{because}");
    assert!(because.contains("resume: not measured, since"), "{because}");
}

/// A keeper that restarts while a proof's Job runs starts no second one: it
/// finds the Job by its proof and reads its result.
#[tokio::test(flavor = "multi_thread")]
async fn a_keeper_that_restarts_during_a_proof_reads_its_job_back() {
    let record = with_notes_scenario(&notes_to_place());
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    {
        let keeper = trial_keeper(&dir, &record, &door, &tries);
        notes_let_in(&keeper, &door, &tries).await;
        tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    }
    let keeper = reopened(&dir, &door, &tries);
    let statuses = ticks_for(&keeper, &door, 4).await;
    assert!(
        statuses.iter().any(|s| matches!(s, Status::Proving { .. })),
        "{statuses:#?}"
    );
    assert_eq!(
        proof_starts(&tries),
        1,
        "the restarted keeper starts no second Job"
    );
    prove_as(&tries, "notes", Some(proved("ppppp", Ok(800))));
    tick_until(&keeper, &door, 10, |k| !notes_proofs(k).is_empty()).await;
    assert_eq!(notes_proofs(&keeper)[0].outcome, Some(Outcome::Done));
    assert_eq!(proof_starts(&tries), 1);
}

/// An agent without scenarios runs no proof: let in, it stays a draft, and
/// the keeper goes idle.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_without_scenarios_runs_no_proof_and_stays_a_draft() {
    let record = with(
        &notes_to_place(),
        &Files::from([(
            "workloads/growth/release-helper/scenarios/remember/scenario.yaml".to_owned(),
            None,
        )]),
    );
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_let_in(&keeper, &door, &tries).await;
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(
        matches!(statuses.last(), Some(Status::Idle { .. })),
        "{statuses:#?}"
    );
    assert_eq!(proof_starts(&tries), 0);
    let (state, because) = notes_view(&keeper);
    assert_eq!(
        state,
        tenir_keeper::state::WorkloadState::Draft,
        "{because}"
    );
}

/// An agent placed again, here with the same image and a new size, is
/// proven again: a proof counts for the placement it was made after.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_placed_again_is_proven_again() {
    let record = with_notes_scenario(&notes_to_place());
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_let_in(&keeper, &door, &tries).await;
    tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    prove_as(&tries, "notes", Some(proved("ppppp", Ok(800))));
    tick_until(&keeper, &door, 10, |k| !notes_proofs(k).is_empty()).await;
    prove_as(&tries, "notes", None);
    let placed_before = notes_entry(&keeper).unwrap();
    let path = "workloads/growth/notes/workload.yaml";
    let text = String::from_utf8(main_now(&keeper).files[path].clone()).unwrap();
    let changed = text.replace("suspendAfter: 10m", "suspendAfter: 9m");
    assert_ne!(changed, text);
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(changed.into_bytes()))]),
    )
    .await;
    // Placed again: the entry changes, and keeps the time it was first
    // placed.
    tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| e != placed_before)
    })
    .await;
    assert_eq!(
        notes_entry(&keeper).unwrap().placed_at,
        placed_before.placed_at
    );
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    // Meanwhile it stays kept by the latest proof of its version, the image
    // that serves, and says its new proof runs.
    let (state, because) = notes_view(&keeper);
    assert_eq!(state, tenir_keeper::state::WorkloadState::Kept, "{because}");
    assert!(
        because.contains(tenir_keeper::proving::PROVING),
        "{because}"
    );
    prove_as(&tries, "notes", Some(proved("ppfff", Ok(800))));
    tick_until(&keeper, &door, 10, |k| notes_proofs(k).len() == 2).await;
    ticks_for(&keeper, &door, 2).await;
    let (state, because) = notes_view(&keeper);
    assert_eq!(
        state,
        tenir_keeper::state::WorkloadState::Unmet,
        "{because}"
    );
    assert_eq!(proof_starts(&tries), 2);
}

/// One proof's Job runs at a time for the whole platform, and a proof that
/// waits to run again holds nobody back: release-helper's proof runs first,
/// and notes', let in meanwhile, waits for it; release-helper's runs tell
/// nothing, its suspend answered 501, so it waits to run again, and notes is
/// proven and kept; the keeper then reads idle while release-helper waits.
#[tokio::test(flavor = "multi_thread")]
async fn one_proof_runs_at_a_time_and_one_that_waits_to_run_again_holds_nobody_back() {
    let record = with(
        &notes_to_place(),
        &Files::from([(
            "workloads/growth/notes/scenarios/keep-a-note/scenario.yaml".to_owned(),
            Some(NOTES_SCENARIO.as_bytes().to_vec()),
        )]),
    );
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_tried(&keeper, &door, &tries).await;
    assert_eq!(proof_starts(&tries), 1, "release-helper's proof runs");
    *tries.seen.lock().unwrap() = Some(started_in(1_300));
    tick_until(&keeper, &door, 20, |k| {
        notes_entry(k).is_some_and(|e| !e.trying)
    })
    .await;
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(
        proof_starts(&tries),
        1,
        "notes waits for release-helper's Job"
    );
    assert!(
        said_of_notes(&keeper).contains(tenir_keeper::proving::WAITS_FOR),
        "{}",
        said_of_notes(&keeper)
    );
    prove_as(
        &tries,
        "release-helper",
        Some(proved_named(
            "remember",
            "nnnnn",
            Err(tenir_keeper::agent_proof::NO_SUSPEND),
        )),
    );
    prove_as(&tries, "notes", Some(proved("ppppp", Ok(900))));
    tick_until(&keeper, &door, 20, |k| !notes_proofs(k).is_empty()).await;
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(
        matches!(statuses.last(), Some(Status::Idle { .. })),
        "{statuses:#?}"
    );
    let (state, because) = notes_view(&keeper);
    assert_eq!(state, tenir_keeper::state::WorkloadState::Kept, "{because}");
    let helper = keeper.agents_said()[&workload("growth/release-helper")].clone();
    assert!(
        helper.contains(tenir_keeper::proving::TOLD_NOTHING),
        "{helper}"
    );
    assert_eq!(proof_starts(&tries), 2);
    assert_eq!(
        tries
            .proofs_at_once
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "never two proofs' Jobs at once"
    );
}

/// `prove_agent_version` proves a version beside the one that serves: two
/// versions of notes are proven one after the other, each by its own Job
/// labelled with its version, neither deleting the other's, and the end of
/// the first is kept while the second runs.
#[tokio::test(flavor = "multi_thread")]
async fn two_versions_of_an_agent_are_proven_one_after_the_other() {
    use tenir_keeper::proving::ProofStep;
    let record = with(
        &notes_to_place(),
        &Files::from([(
            "workloads/growth/release-helper/scenarios/remember/scenario.yaml".to_owned(),
            None,
        )]),
    );
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    notes_let_in(&keeper, &door, &tries).await;
    // The record with notes' scenario, which the keeper does not tick on:
    // the versions are proven by the call alone.
    let main = with_notes_scenario(&main_now(&keeper));
    let platform = main.platforms[&lab()].clone();
    let one = notes_entry(&keeper).unwrap();
    let mut two = one.clone();
    two.image = tenir_record::values::ImageRef::parse(&format!(
        "ghcr.io/acme/agents/notes@sha256:{}",
        "b".repeat(64)
    ))
    .unwrap();
    let v1 = tenir_packs::render::version_name(&one.image).unwrap();
    let v2 = tenir_packs::render::version_name(&two.image).unwrap();
    assert_ne!(v1, v2);
    let prove = |entry: &PlacedAgent, version: &Name| {
        futures_lite_block_ok(keeper.prove_agent_version(
            &main,
            &platform,
            tries.as_ref(),
            entry,
            version,
            "#beside",
        ))
    };
    assert!(matches!(prove(&one, &v1), ProofStep::Going(_)));
    let ProofStep::Waits(words) = prove(&two, &v2) else {
        panic!("one proof's Job at a time")
    };
    assert!(words.contains(tenir_keeper::proving::WAITS_FOR), "{words}");
    let jobs = || -> Vec<(String, String)> {
        tries
            .proofs
            .lock()
            .unwrap()
            .iter()
            .map(|(j, _)| proof_of(j))
            .collect()
    };
    assert_eq!(jobs(), [("notes".to_owned(), v1.to_string())]);
    prove_as(&tries, "notes", Some(proved("ppppp", Ok(900))));
    assert!(matches!(prove(&one, &v1), ProofStep::Ended { .. }));
    prove_as(&tries, "notes", None);
    assert!(matches!(prove(&two, &v2), ProofStep::Going(_)));
    assert_eq!(jobs(), [("notes".to_owned(), v2.to_string())]);
    // The first's end is kept, and asking for it leaves the second's Job.
    assert!(matches!(prove(&one, &v1), ProofStep::Ended { .. }));
    assert_eq!(jobs(), [("notes".to_owned(), v2.to_string())]);
    let job = tries.proofs.lock().unwrap()[0].0.clone();
    let args = job.spec.unwrap().template.spec.unwrap().containers[0]
        .args
        .clone()
        .unwrap();
    assert!(args[2].ends_with(&format!("/_candidate/{v2}")), "{args:?}");
}

fn futures_lite_block_ok<T>(f: impl Future<Output = Result<T, tenir_keeper::Error>>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f)).unwrap()
}

/// A proof that keeps telling nothing tells the team once, when its pause
/// reaches its longest: what the last try saw, and that Tenir keeps trying.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_keeps_telling_nothing_tells_the_team_once_at_its_longest_pause() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let charter = with_charter(&notes_to_place(), |c| {
        format!("{c}notify:\n  teams:\n    growth: tenir-notify-growth\n")
    });
    let record = with_notes_scenario(&charter);
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let mut keeper = trial_keeper(&dir, &record, &door, &tries).with_notifier(Arc::new(
        tenir_keeper::notify::Notifier {
            webhooks: Box::new(Hook(server.uri())),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        },
    ));
    // Two pauses: the first, then the longest.
    keeper.proof_first_pause = std::time::Duration::from_secs(60);
    keeper.proof_pause_cap = std::time::Duration::from_secs(120);
    notes_let_in(&keeper, &door, &tries).await;
    tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    let before = posts(&server).await;
    let nothing = || Some(proved("nnnnn", Err(tenir_keeper::agent_proof::NO_SUSPEND)));
    prove_as(&tries, "notes", nothing());
    // The first proof told nothing: a pause of one minute, nobody told.
    tick_until(&keeper, &door, 10, |k| {
        said_of_notes(k).contains(tenir_keeper::proving::TOLD_NOTHING)
    })
    .await;
    assert_eq!(told_count(&server, before).await, 0);
    // Each next proof tells nothing too; the second's pause is the longest.
    for n in 2..=4 {
        prove_as(&tries, "notes", None);
        keeper.move_serving_clock(std::time::Duration::from_secs(150));
        tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == n).await;
        prove_as(&tries, "notes", nothing());
        tick_until(&keeper, &door, 10, |k| {
            said_of_notes(k).contains(tenir_keeper::proving::TOLD_NOTHING)
        })
        .await;
    }
    assert_eq!(told_count(&server, before).await, 1, "told once");
    let body: String = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .find(|b| b.contains("keeps telling nothing"))
        .unwrap();
    assert!(
        body.contains("growth/notes's proof keeps telling nothing of its image, 2 times in a row")
            && body.contains("does not take a scenario")
            && body.contains("Tenir keeps trying it every 2 minutes")
            && body.contains(&tenir_keeper::serving_trial::try_costs(
                6,
                &format!(
                    "its version {}",
                    notes_entry(&keeper).unwrap().version_name().unwrap()
                )
            )),
        "{body}"
    );
}

/// How many posts since the first `before` say that a proof keeps telling
/// nothing.
async fn told_count(server: &wiremock::MockServer, before: usize) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .skip(before)
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .filter(|b| b.contains("keeps telling nothing"))
        .count()
}

/// A proof change that its gate refuses is said for its agent, and holds no
/// other agent's proof back: notes' proof change, the first in the
/// platform's order, fails its gate, and release-helper, after it, is
/// proven all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_change_its_gate_refuses_holds_no_other_agent_s_proof_back() {
    let record = with_notes_scenario(&notes_to_place());
    let files: Files = record
        .files
        .iter()
        .map(|(path, bytes)| (path.clone(), Some(bytes.clone())))
        .collect();
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|input: &tenir_githost::local::GateInput<'_>| {
            let changed = tenir_githost::repo::run(
                input.repository,
                &["diff", "--name-only", &input.base.0, &input.head.0],
            )
            .unwrap_or_default();
            if changed.contains("prove-growth-notes") {
                Gate::Failed {
                    summary: "the proof's entry is refused here".into(),
                }
            } else {
                Gate::Passed
            }
        }),
    )
    .unwrap();
    let door = Door::default();
    let tries = proving_tries();
    let mut checks = tenir_keeper::checks::platform::PlatformChecks::new(door.clone());
    checks.attempts = 1;
    checks.pause = std::time::Duration::ZERO;
    let source = GitDir(host.repository().to_owned());
    let mut keeper = Keeper::new(lab(), host, source, packs())
        .with_trials(tries.clone())
        .with(tenir_keeper::NoEngine, checks, inputs());
    keeper.driver_pass = std::time::Duration::ZERO;
    // notes is proven first, and its proof change is refused and stays open.
    notes_let_in(&keeper, &door, &tries).await;
    prove_as(&tries, "notes", Some(proved("ppppp", Ok(900))));
    tick_until(&keeper, &door, 20, |k| {
        said_of_notes(k).contains("failed its gate")
    })
    .await;
    // Then alice gives release-helper its scenario: it is proven all the
    // same.
    owner_changes(
        &keeper.host,
        Files::from([(
            "workloads/growth/release-helper/scenarios/remember/scenario.yaml".to_owned(),
            Some(
                fixture().files["workloads/growth/release-helper/scenarios/remember/scenario.yaml"]
                    .clone(),
            ),
        )]),
    )
    .await;
    prove_as(
        &tries,
        "release-helper",
        Some(proved_named("remember", "ppppp", Ok(900))),
    );
    tick_until(&keeper, &door, 20, |k| {
        main_now(k)
            .changelog
            .keys()
            .any(|(_, id)| id.as_str().starts_with("prove-growth-release-helper-"))
    })
    .await;
    assert!(
        notes_proofs(&keeper).is_empty(),
        "notes' proof change was refused"
    );
    assert!(said_of_notes(&keeper).contains("failed its gate"));
}

/// Only an annotated proof Job of a placed version holds the platform's one
/// place: a Job that only bears the label is no proof and holds nothing; a
/// proof Job of a version no longer placed is deleted, not waited for; and
/// a list of Jobs that cannot be read starts nothing.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_proof_job_of_a_placed_version_holds_the_place_and_an_unread_list_starts_nothing() {
    let record = with_notes_scenario(&notes_to_place());
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    tries.foreign.lock().unwrap().extend([
        ("release-helper".to_owned(), "v4be1a3c5".to_owned(), false),
        ("notes".to_owned(), "v0ld0ld0".to_owned(), true),
    ]);
    *tries.list_fails.lock().unwrap() = Some("the API server did not answer".into());
    notes_let_in(&keeper, &door, &tries).await;
    ticks_for(&keeper, &door, 2).await;
    assert_eq!(
        proof_starts(&tries),
        0,
        "nothing starts while the list cannot be read"
    );
    let said = said_of_notes(&keeper);
    assert!(said.contains(tenir_keeper::proving::CANNOT_TELL), "{said}");
    *tries.list_fails.lock().unwrap() = None;
    tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    // The old version's Job was deleted; the unannotated Job is no proof.
    let foreign = tries.foreign.lock().unwrap().clone();
    assert_eq!(
        foreign,
        [("release-helper".to_owned(), "v4be1a3c5".to_owned(), false)]
    );
    prove_as(&tries, "notes", Some(proved("ppppp", Ok(900))));
    tick_until(&keeper, &door, 10, |k| !notes_proofs(k).is_empty()).await;
}

/// A plan whose runs cannot fit in the Job's time is refused: the status
/// says why and what would fit, no Job starts, and the team is told once,
/// however many ticks it stays so.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_cannot_fit_is_said_and_told_to_the_team_once() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let charter = with_charter(&notes_to_place(), |c| {
        format!("{c}notify:\n  teams:\n    growth: tenir-notify-growth\n")
    });
    let record = with(
        &with_notes_scenario(&charter),
        &Files::from([(
            "workloads/growth/notes/scenarios/keep-a-note/scenario.yaml".to_owned(),
            Some(
                NOTES_SCENARIO
                    .replace("goal: Keep a note\n", "goal: Keep a note\nruns: 100\n")
                    .into_bytes(),
            ),
        )]),
    );
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries).with_notifier(Arc::new(
        tenir_keeper::notify::Notifier {
            webhooks: Box::new(Hook(server.uri())),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        },
    ));
    notes_let_in(&keeper, &door, &tries).await;
    let before = posts(&server).await;
    ticks_for(&keeper, &door, 4).await;
    assert_eq!(proof_starts(&tries), 0);
    let said = said_of_notes(&keeper);
    assert!(
        said.contains(tenir_keeper::agent_proof::DOES_NOT_FIT)
            && said.contains("What fits: at most"),
        "{said}"
    );
    let told: Vec<String> = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .skip(before)
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .filter(|b| b.contains("proof cannot run"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("What fits: at most"), "{told:?}");
    let (state, _) = notes_view(&keeper);
    assert_eq!(state, tenir_keeper::state::WorkloadState::Unmet);
}

// A new version proven by the agent's scenarios before new sessions get it.

/// growth/release-helper's proof entries on main now.
fn helper_proofs(keeper: &DoorKeeper) -> Vec<(String, ChangelogEntry)> {
    main_now(keeper)
        .changelog
        .iter()
        .filter(|((_, id), _)| id.as_str().starts_with("prove-growth-release-helper-"))
        .map(|((_, id), e)| (id.to_string(), e.clone()))
        .collect()
}

/// What the keeper's last views say of growth/release-helper.
fn helper_view(keeper: &DoorKeeper) -> (tenir_keeper::state::WorkloadState, String) {
    let view = keeper
        .last_views()
        .expect("the tick's views")
        .workloads
        .into_iter()
        .find(|v| v.workload == "growth/release-helper")
        .expect("release-helper has a view");
    (view.state, view.because)
}

fn said_of_helper(keeper: &DoorKeeper) -> String {
    keeper
        .agents_said()
        .get(&workload("growth/release-helper"))
        .cloned()
        .unwrap_or_default()
}

/// What release-helper's scenario saw of a version: `runs`, one letter
/// each, and a resume within its time.
fn remembered(runs: &str) -> tenir_keeper::agent_proof::Seen {
    proved_named("remember", runs, Ok(900))
}

/// Every agent placed and serving, proofs run, and release-helper's version
/// that serves proven and kept by its scenario: the keeper and its trials.
async fn helper_kept(dir: &TempDir, record: &Snapshot, door: &Door) -> (DoorKeeper, Arc<Tries>) {
    let tries = proving_tries();
    let keeper = trial_keeper(dir, record, door, &tries);
    tick_until(&keeper, door, 20, |_| proof_starts(&tries) == 1).await;
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    tick_until(&keeper, door, 20, |k| !helper_proofs(k).is_empty()).await;
    prove_as(&tries, "release-helper", None);
    ticks_for(&keeper, door, 1).await;
    let (state, because) = helper_view(&keeper);
    assert_eq!(state, tenir_keeper::state::WorkloadState::Kept, "{because}");
    (keeper, tries)
}

/// The proof Jobs the keeper started, by the version each proves.
fn proven_versions(tries: &Tries) -> Vec<String> {
    tries
        .proofs
        .lock()
        .unwrap()
        .iter()
        .map(|(job, _)| proof_of(job).1)
        .collect()
}

/// The switch of release-helper to `version`.
fn helper_switch(version: &str) -> String {
    tenir_keeper::serving_trial::switch_title(&workload("growth/release-helper"), version, &lab())
}

/// The comments that say a next version's proof failed, on every pull
/// request.
fn proof_failed_comments(keeper: &DoorKeeper) -> Vec<(u64, String)> {
    let mut found = Vec::new();
    for number in 1.. {
        let change = tenir_githost::ChangeRef {
            number,
            branch: String::new(),
        };
        let Ok(comments) = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(keeper.host.comments(&change))
        }) else {
            break;
        };
        found.extend(
            comments
                .into_iter()
                .map(|c| c.body)
                .filter(|b| b.contains("<!-- tenir:proof-beside failed "))
                .map(|b| (number, b)),
        );
    }
    found
}

/// A new version of an agent with scenarios is proven before new sessions
/// get it: once its trial passed, one proof's Job, as the team's scenario
/// account, runs the scenario in fresh sessions of the new version through
/// its candidate route, while the version that serves serves on and keeps
/// its verdict. The verdict is written under the new version's own stem by
/// a change Tenir merges alone, and only then does the switch open. After
/// the switch the agent reads kept at once, and no second proof of the
/// version starts because it now serves, a keeper that restarts included.
/// Fails when the switch follows the trial alone, or when the version is
/// proven again once it serves.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_is_proven_before_its_switch_and_not_again_once_it_serves() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    let first = helper_entry(&keeper);
    let v1 = first.version_name().unwrap().to_string();
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    let statuses = tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    let beside = opened_titles(&statuses);
    assert_eq!(proof_starts(&tries), 1, "no proof while it is tried");
    let next = helper_entry(&keeper).next.unwrap();
    let v2 = next.version_name().unwrap().to_string();

    // Its trial passes: its proof runs, through its own candidate route,
    // and no switch opens meanwhile.
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let statuses = tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    assert_eq!(proven_versions(&tries), std::slice::from_ref(&v2));
    let (job, _) = tries.proofs.lock().unwrap()[0].clone();
    let pod = job.spec.unwrap().template.spec.unwrap();
    assert_eq!(pod.service_account_name.as_deref(), Some("tenir-scenario"));
    let args = pod.containers[0].args.clone().unwrap();
    assert!(
        args[2].ends_with(&format!("/growth/release-helper/_candidate/{v2}")),
        "{args:?}"
    );
    for status in ticks_for(&keeper, &door, 2).await {
        assert!(matches!(status, Status::Proving { .. }), "{status:?}");
    }
    let said = said_of_helper(&keeper);
    assert!(
        said.starts_with(&format!(
            "{}: {}",
            tenir_keeper::serving_trial::next_not_serving(&v1, &v2),
            tenir_keeper::serving_trial::PROVEN_FIRST
        )) && said.contains(tenir_keeper::proving::PROVING),
        "{said}"
    );
    let (state, because) = helper_view(&keeper);
    assert_eq!(
        state,
        tenir_keeper::state::WorkloadState::Kept,
        "the version that serves keeps its verdict: {because}"
    );
    assert_eq!(helper_entry(&keeper).without_next(), first);

    // It passes: its verdict first, under its own stem, then the switch.
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(
        opened_titles(&statuses),
        [
            "growth/release-helper passes its scenarios on lab".to_owned(),
            helper_switch(&v2)
        ]
    );
    let proofs = helper_proofs(&keeper);
    assert_eq!(proofs.len(), 2, "{proofs:#?}");
    let stem = tenir_keeper::agent_proof::stem(&next);
    let (id, verdict) = proofs
        .iter()
        .find(|(id, _)| id.starts_with(&stem))
        .expect("a verdict under the new version's own stem");
    assert_ne!(stem, tenir_keeper::agent_proof::stem(&first), "{id}");
    assert_eq!(verdict.outcome, Some(Outcome::Done));
    assert!(
        tenir_keeper::agent_proof::proven_template(verdict).is_some(),
        "{}",
        verdict.reason
    );
    assert_eq!(
        beside.len(),
        1,
        "the change that placed it beside: {beside:?}"
    );

    // Once it serves: kept at once, by that verdict, and proven no more.
    ticks_for(&keeper, &door, 1).await;
    let (state, because) = helper_view(&keeper);
    assert_eq!(state, tenir_keeper::state::WorkloadState::Kept, "{because}");
    assert!(
        because.contains(tenir_keeper::agent_proof::PASSED),
        "{because}"
    );
    prove_as(&tries, "release-helper", None);
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    assert_eq!(proof_starts(&tries), 2, "no second proof once it serves");
    drop(keeper);
    let keeper = reopened(&dir, &door, &tries);
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    assert_eq!(
        proof_starts(&tries),
        2,
        "no second proof after a restart either"
    );
    assert_eq!(helper_proofs(&keeper).len(), 2);
}

/// A new version whose proof fails stays beside, serving nobody: the
/// version that serves goes on serving and stays kept, the failure is said
/// in the agent's status and once on the owner's pull request, with the
/// first failure, and no decision is opened. A day later it is proven
/// again by itself, and a pass then gives it to new sessions. Fails when
/// the switch follows a failed proof, or the failure is said again.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_proof_leaves_the_new_version_beside_and_the_one_that_serves_kept() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    let first = helper_entry(&keeper);
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    let v2 = helper_entry(&keeper)
        .next
        .unwrap()
        .version_name()
        .unwrap()
        .to_string();
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    prove_as(&tries, "release-helper", Some(remembered("ppfff")));
    let statuses = tick_until(&keeper, &door, 20, |k| {
        said_of_helper(k).contains(tenir_keeper::serving_trial::PROOF_FAILED_BESIDE)
    })
    .await;
    assert_eq!(
        opened_titles(&statuses),
        ["growth/release-helper fails its scenarios on lab"]
    );
    let statuses = ticks_for(&keeper, &door, 4).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    let entry = helper_entry(&keeper);
    assert_eq!(entry.without_next(), first, "the old version serves on");
    assert!(entry.next.is_some(), "the new one stays beside");
    let said = said_of_helper(&keeper);
    assert!(
        said.contains(tenir_keeper::agent_proof::FAILED) && said.contains("first failure:"),
        "{said}"
    );
    let (state, because) = helper_view(&keeper);
    assert_eq!(
        state,
        tenir_keeper::state::WorkloadState::Kept,
        "the failed proof is the new version's: {because}"
    );
    // Each verdict is named by its version: a resize shares the image's
    // digest with the version it resizes.
    assert!(
        because.contains("of its version v4be1a3c5 that serves")
            && because.contains(&format!("its new version {v2} is placed")),
        "{because}"
    );
    assert!(
        said.contains(&format!("of its new version {v2}:")),
        "{said}"
    );
    let comments = proof_failed_comments(&keeper);
    assert_eq!(comments.len(), 1, "said once: {comments:#?}");
    assert!(
        comments[0].1.contains("first failure:")
            && comments[0].1.contains("serves every caller as before"),
        "{}",
        comments[0].1
    );
    assert!(main_now(&keeper).decisions.is_empty(), "no decision");
    assert_eq!(proof_starts(&tries), 2);

    // A day later, proven again by itself; its pass gives it to new
    // sessions, and the failure is not said again.
    prove_as(&tries, "release-helper", None);
    keeper.move_serving_clock(tenir_keeper::serving_trial::TRIED_AGAIN_AFTER);
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 3).await;
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(
        opened_titles(&statuses),
        [
            "growth/release-helper passes its scenarios on lab".to_owned(),
            helper_switch(&v2)
        ]
    );
    assert_eq!(proof_failed_comments(&keeper).len(), 1);
}

/// A proof that decides nothing, its runs having told nothing, writes no
/// verdict and never switches: the new version stays beside, the status
/// says what the proof saw and when it runs again, and it runs again after
/// the proof's own pause. Fails when the switch follows a proof that
/// decided nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_decides_nothing_never_switches() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    prove_as(
        &tries,
        "release-helper",
        Some(proved_named(
            "remember",
            "nnnnn",
            Err(tenir_keeper::agent_proof::NO_SUSPEND),
        )),
    );
    tick_until(&keeper, &door, 10, |k| {
        said_of_helper(k).contains(tenir_keeper::proving::TOLD_NOTHING)
    })
    .await;
    prove_as(&tries, "release-helper", None);
    let statuses = ticks_for(&keeper, &door, 4).await;
    assert!(opened_titles(&statuses).is_empty(), "{statuses:#?}");
    assert!(helper_entry(&keeper).next.is_some(), "it stays beside");
    assert_eq!(helper_proofs(&keeper).len(), 1, "no verdict written");
    let said = said_of_helper(&keeper);
    assert!(
        said.contains(tenir_keeper::serving_trial::PROVEN_FIRST)
            && said.contains("the next runs at"),
        "{said}"
    );
    assert_eq!(proof_starts(&tries), 2, "not before its pause");
    // After the pause, it runs again.
    keeper.move_serving_clock(tenir_keeper::proving::FIRST_PAUSE);
    tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 3).await;
    assert!(helper_entry(&keeper).next.is_some());
}

/// An agent with no scenario gets its new version once its trial passes,
/// as before: no proof runs. Fails when the switch waits for a proof that
/// cannot run.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_scenario_the_switch_follows_the_trial() {
    let record = with(
        &all_serving(),
        &Files::from([(
            "workloads/growth/release-helper/scenarios/remember/scenario.yaml".to_owned(),
            None,
        )]),
    );
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(opened_titles(&statuses), [helper_switch("v5ce1a3c5")]);
    assert_eq!(proof_starts(&tries), 0);
}

/// A proof counts for the template it ran on. Between the merge of a new
/// version's verdict and the merge of its switch, a charter change of the
/// model credential's variable renders the version as another template:
/// the switch is closed, since main moved past it, and the version is
/// tried and proven again before new sessions get it. Fails when the
/// verdict of the old template opens the switch.
#[tokio::test(flavor = "multi_thread")]
async fn a_charter_change_between_the_proof_and_the_switch_proves_the_version_again() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    // Up to the switch's change, opened and not merged.
    let switch = helper_switch("v5ce1a3c5");
    let mut opened = false;
    for _ in 0..20 {
        let statuses = ticks_for(&keeper, &door, 1).await;
        if opened_titles(&statuses).contains(&switch) {
            opened = true;
            break;
        }
    }
    assert!(opened, "the switch's change opened");
    assert!(helper_entry(&keeper).next.is_some(), "not merged yet");
    let template = |k: &DoorKeeper| {
        helper_proofs(k)
            .iter()
            .filter_map(|(_, e)| tenir_keeper::agent_proof::proven_template(e).map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let before = template(&keeper);
    assert_eq!(before.len(), 2, "the version that serves and the new one");
    credential_env_changes(&keeper).await;
    tick_until(&keeper, &door, 40, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(starts(&tries), 2, "tried again");
    assert_eq!(proof_starts(&tries), 3, "proven again");
    let after = template(&keeper);
    assert_eq!(after.len(), 3, "{after:?}");
    assert!(after.iter().any(|t| !before.contains(t)), "{after:?}");
}

/// Going back to an earlier version that served, which needs no trial,
/// needs no new proof while that version's verdict stands. Fails when the
/// version is proven again once it serves again.
#[tokio::test(flavor = "multi_thread")]
async fn going_back_to_a_version_with_a_verdict_proves_nothing_again() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    let first = helper_entry(&keeper);
    let v1 = first.version_name().unwrap().to_string();
    *door.actors.lock().unwrap() = Some(BTreeMap::new());
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *door.actors.lock().unwrap() = Some(BTreeMap::from([(
        "growth".to_owned(),
        vec![helper_template(&keeper, &v1)],
    )]));
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    prove_as(&tries, "release-helper", None);
    owner_edits(&keeper, |t| t.replace("sha256:5ce1a3c5", "sha256:4be1a3c5")).await;
    tick_until(&keeper, &door, 20, |k| {
        helper_entry(k).version_name().unwrap().as_str() == v1
    })
    .await;
    let statuses = ticks_for(&keeper, &door, 3).await;
    assert!(
        !opened_titles(&statuses)
            .iter()
            .any(|t| t.contains("its scenarios")),
        "{statuses:#?}"
    );
    assert_eq!(proof_starts(&tries), 2, "no new proof");
    assert_eq!(starts(&tries), 1, "no new trial");
    let (state, because) = helper_view(&keeper);
    assert_eq!(state, tenir_keeper::state::WorkloadState::Kept, "{because}");
}

/// A switch already open for a new version whose agent has scenarios, and
/// for which main holds no verdict that keeps the version, does not merge:
/// such as one a keeper opened before it proved new versions, or before the
/// agent had scenarios. Tenir closes it with its own mark and why, proves
/// the version while it is beside, and opens the switch again once the
/// verdict keeps it. Fails when the open switch merges on its gate alone.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_switch_without_a_kept_verdict_is_closed_and_the_version_proven_first() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    // A keeper that runs no proof opens the switch.
    let switch = helper_switch("v5ce1a3c5");
    let mut number = None;
    for _ in 0..20 {
        for status in ticks_for(&keeper, &door, 1).await {
            if let Status::Opened { change, title } = status
                && title == switch
            {
                number = Some(change);
            }
        }
        if number.is_some() {
            break;
        }
    }
    let number = number.expect("the switch's change opened");
    // Proofs run from now on: the open switch is closed, not merged.
    tries
        .proving
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let statuses = tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    assert!(
        helper_entry(&keeper).next.is_some(),
        "not switched: {statuses:#?}"
    );
    let closed = bodies(
        &keeper,
        &tenir_githost::ChangeRef {
            number,
            branch: String::new(),
        },
    );
    assert!(
        closed
            .iter()
            .any(|b| b.starts_with(tenir_keeper::branch::CLOSED_BY_TENIR)
                && b.contains("no verdict of them that keeps its new version v5ce1a3c5")),
        "{closed:#?}"
    );
    assert_eq!(proven_versions(&tries), ["v5ce1a3c5".to_owned()]);
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(
        opened_titles(&statuses),
        [
            "growth/release-helper passes its scenarios on lab".to_owned(),
            switch
        ]
    );
}

/// A change placed over a new version whose proof runs ends that proof's
/// Job with its trial's: at the next tick the platform's one place for
/// proofs is free, and no Job of the old proof runs against the candidate
/// route of what is placed over it, which is tried and then proven afresh.
/// Fails when the old proof's Job runs on until its deadline.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_placed_over_a_version_under_proof_ends_its_proof() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    assert_eq!(proven_versions(&tries), ["v5ce1a3c5".to_owned()]);
    *tries.seen.lock().unwrap() = None;
    owner_edits(&keeper, |t| t.replace("sha256:5ce1a3c5", "sha256:6de1a3c5")).await;
    ticks_for(&keeper, &door, 1).await;
    assert!(
        proven_versions(&tries).is_empty(),
        "the old proof's Job is gone at the next tick"
    );
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 2).await;
    assert_eq!(
        helper_entry(&keeper)
            .next
            .unwrap()
            .version_name()
            .unwrap()
            .as_str(),
        "v6de1a3c5"
    );
    assert!(proven_versions(&tries).is_empty(), "none while it is tried");
    assert_eq!(proof_starts(&tries), 2);
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 3).await;
    assert_eq!(proven_versions(&tries), ["v6de1a3c5".to_owned()]);
}

/// A new version that keeps failing its proof beside tells the team once
/// for its placement, not at each daily try; the status and the comment on
/// the owner's pull request say what the next try costs and when it comes.
/// Fails when each daily try tells the team again.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_keeps_failing_beside_tells_the_team_once() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let record = with_charter(&all_serving(), |c| {
        format!("{c}notify:\n  teams:\n    growth: tenir-notify-growth\n")
    });
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries).with_notifier(Arc::new(
        tenir_keeper::notify::Notifier {
            webhooks: Box::new(Hook(server.uri())),
            http: reqwest::Client::new(),
            record_url: "https://github.com/acme/record".into(),
        },
    ));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 1).await;
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    tick_until(&keeper, &door, 20, |k| !helper_proofs(k).is_empty()).await;
    prove_as(&tries, "release-helper", None);
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    for n in [2, 3] {
        tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == n).await;
        prove_as(&tries, "release-helper", Some(remembered("ppfff")));
        tick_until(&keeper, &door, 20, |k| {
            helper_proofs(k).len() == n
                && said_of_helper(k).contains(tenir_keeper::serving_trial::PROOF_FAILED_BESIDE)
        })
        .await;
        ticks_for(&keeper, &door, 2).await;
        prove_as(&tries, "release-helper", None);
        if n == 2 {
            keeper.move_serving_clock(tenir_keeper::serving_trial::TRIED_AGAIN_AFTER);
        }
    }
    assert_eq!(
        posts_saying(&server, "new version v5ce1a3c5 does not serve").await,
        1,
        "told once for its placement"
    );
    let said = said_of_helper(&keeper);
    assert!(
        said.contains(&tenir_keeper::serving_trial::try_costs(
            6,
            "the new version"
        )) && said.contains("Tenir proves it again by itself at"),
        "{said}"
    );
    let comments = proof_failed_comments(&keeper);
    assert_eq!(comments.len(), 1, "{comments:#?}");
    assert!(
        comments[0].1.contains("each try opens up to 6 sessions"),
        "{}",
        comments[0].1
    );
    assert!(helper_entry(&keeper).next.is_some());
}

/// release-helper switched from v1 to v5ce1a3c5 and back to v1, with a
/// session left on v1 so that it stays live. The keeper.
async fn helper_back_to_v1(
    dir: &TempDir,
    door: &Door,
    tries: &Arc<Tries>,
    keeper: DoorKeeper,
) -> DoorKeeper {
    let v1 = helper_entry(&keeper).version_name().unwrap().to_string();
    *door.actors.lock().unwrap() = Some(BTreeMap::new());
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, door, 20, |_| starts(tries) == 1).await;
    *door.actors.lock().unwrap() = Some(BTreeMap::from([(
        "growth".to_owned(),
        vec![helper_template(&keeper, &v1)],
    )]));
    *tries.seen.lock().unwrap() = Some(started_in(900));
    let proofs = proof_starts(tries);
    if tries.runs_proofs() {
        tick_until(&keeper, door, 20, |_| proof_starts(tries) == proofs + 1).await;
        prove_as(tries, "release-helper", Some(remembered("ppppp")));
    }
    tick_until(&keeper, door, 20, |k| helper_entry(k).next.is_none()).await;
    prove_as(tries, "release-helper", None);
    owner_edits(&keeper, |t| t.replace("sha256:5ce1a3c5", "sha256:4be1a3c5")).await;
    tick_until(&keeper, door, 20, |k| {
        helper_entry(k).version_name().unwrap().as_str() == v1
    })
    .await;
    let _ = dir;
    keeper
}

/// Going back to an earlier version that has no verdict, one that served
/// before its agent's proofs ran, needs no trial, and it is proven once it
/// serves, as the version that serves. Fails when it stays unproven.
#[tokio::test(flavor = "multi_thread")]
async fn going_back_to_a_version_with_no_verdict_proves_it_once_it_serves() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let v1 = helper_entry(&keeper).version_name().unwrap().to_string();
    let keeper = helper_back_to_v1(&dir, &door, &tries, keeper).await;
    assert!(helper_proofs(&keeper).is_empty());
    tries
        .proving
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tick_until(&keeper, &door, 10, |_| proof_starts(&tries) == 1).await;
    assert_eq!(proven_versions(&tries), [v1]);
    assert_eq!(starts(&tries), 1, "no new trial");
}

/// A keeper that restarts between a new version's verdict and its switch
/// reads the verdict from main: it opens the switch, and runs no second
/// proof. Fails when the verdict is held in memory alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_keeper_restarted_between_the_verdict_and_the_switch_switches_without_a_second_proof() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    // Up to the verdict's merge, before the switch opens.
    tick_until(&keeper, &door, 20, |k| helper_proofs(k).len() == 2).await;
    assert!(helper_entry(&keeper).next.is_some());
    drop(keeper);
    let keeper = reopened(&dir, &door, &tries);
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(opened_titles(&statuses), [helper_switch("v5ce1a3c5")]);
    assert_eq!(proof_starts(&tries), 2, "no second proof");
    assert_eq!(starts(&tries), 2, "the trial, in memory alone, runs again");
}

/// The owner's agent with no scenario has a new version beside: a scenario
/// added while it is beside, before its trial passes, proves the version
/// before its switch. Fails when the switch follows the trial alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_scenario_added_while_a_version_is_beside_proves_it_before_its_switch() {
    let path = "workloads/growth/release-helper/scenarios/remember/scenario.yaml";
    let base = all_serving();
    let scenario = base.files[path].clone();
    let record = with(&base, &Files::from([(path.to_owned(), None)]));
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = proving_tries();
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    owner_changes(
        &keeper.host,
        Files::from([(path.to_owned(), Some(scenario))]),
    )
    .await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 1).await;
    assert_eq!(proven_versions(&tries), ["v5ce1a3c5".to_owned()]);
    assert!(helper_entry(&keeper).next.is_some(), "not before its proof");
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(
        opened_titles(&statuses),
        [
            "growth/release-helper passes its scenarios on lab".to_owned(),
            helper_switch("v5ce1a3c5")
        ]
    );
}

/// The agent's last scenario taken away while its new version's proof runs
/// beside: there is nothing left to prove it with, so the proof's Job ends
/// and the switch follows the trial, as for an agent with no scenario;
/// waiting for a scenario that may never come would leave the version
/// beside for good. Fails when the Job runs on, holding the place, or the
/// switch waits.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_scenario_taken_away_while_a_version_is_beside_lets_the_trial_switch_it() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    owner_changes(
        &keeper.host,
        Files::from([(
            "workloads/growth/release-helper/scenarios/remember/scenario.yaml".to_owned(),
            None,
        )]),
    )
    .await;
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(opened_titles(&statuses), [helper_switch("v5ce1a3c5")]);
    assert!(proven_versions(&tries).is_empty(), "its Job is gone");
    assert_eq!(proof_starts(&tries), 2);
}

/// How many posts the server received that say `words`.
async fn posts_saying(server: &wiremock::MockServer, words: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .filter(|b| b.contains(words))
        .count()
}

/// A second head of a declaration, pushed while the first head's draft
/// version is placed and its Job runs, waits for that draft version to come
/// off, then is placed and tried: its card says it was tried, never that
/// the gate refuses its draft version.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_head_waits_for_the_first_head_s_draft_version_then_is_tried() {
    let record = all_placed();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    // The first head's draft version is placed, and its Job runs.
    tick_until(&keeper, &door, 12, |_| {
        !tries.started.lock().unwrap().is_empty()
    })
    .await;
    let first = trial_entries(&keeper);
    assert_eq!(first.len(), 1, "{first:#?}");
    // Another ready path: another draft version of the same agent.
    keeper
        .host
        .push_to_change_as(
            &helper,
            helper_files("helper:1.0", "  ready: /ready\n"),
            "alice",
        )
        .unwrap();
    tick_until(&keeper, &door, 20, |_| {
        tries.starts.load(std::sync::atomic::Ordering::SeqCst) == 2
    })
    .await;
    let second = trial_entries(&keeper);
    assert_eq!(second.len(), 1, "{second:#?}");
    assert_ne!(second[0], first[0]);
    assert_eq!(
        second[0]
            .serve
            .ready
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("/ready")
    );
    *tries.seen.lock().unwrap() = Some(started_in(1_400));
    tick_until(&keeper, &door, 16, |k| {
        card_of(k, &helper).is_some() && trial_entries(k).is_empty()
    })
    .await;
    let card = card_of(&keeper, &helper).unwrap();
    assert!(!card.contains("not tried"), "{card}");
    assert!(card.contains("tried once"), "{card}");
}

/// On a main that does not read, the keeper moves nothing on: each tick
/// says the record is invalid, and an open declaration gets no trial's
/// change, no draft version and no card, so no change the gate must fail
/// is opened for it.
#[tokio::test(flavor = "multi_thread")]
async fn on_a_main_that_does_not_read_no_trial_is_placed() {
    let mut files = all_placed().files;
    files.insert(
        "workloads/growth/broken/workload.yaml".into(),
        b"kind: Workload\nversion: v1alpha1\n".to_vec(),
    );
    let (record, errors) = Snapshot::from_files(files);
    assert!(!errors.is_empty());
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let tries = Arc::new(Tries::default());
    let keeper = trial_keeper(&dir, &record, &door, &tries);
    let helper = keeper
        .host
        .open_change_as(declared_agent("helper"), "alice")
        .unwrap();
    for _ in 0..4 {
        let status = keeper.tick().await;
        assert!(matches!(status, Status::Invalid { .. }), "{status:#?}");
    }
    assert_eq!(pulls(&dir), 1, "only alice's declaration is open");
    assert!(card_of(&keeper, &helper).is_none());
    assert_eq!(tries.starts.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// A verdict counts for the template its runs met. A kept agent whose
/// charter changes the model credential's variable is rendered as another
/// template: a second proof's Job starts and runs on it, and its verdict
/// names the new template; no entry is written for it without a Job, from
/// the runs of the template before. Fails when the proof's end is
/// remembered across templates.
#[tokio::test(flavor = "multi_thread")]
async fn a_charter_change_of_the_serving_template_proves_the_agent_again_on_it() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    let before = helper_template_of(&helper_entry(&keeper), &main_now(&keeper));
    let templates = |k: &DoorKeeper| -> Vec<String> {
        helper_proofs(k)
            .iter()
            .filter_map(|(_, e)| tenir_keeper::agent_proof::proven_template(e).map(str::to_owned))
            .collect()
    };
    assert_eq!(templates(&keeper), std::slice::from_ref(&before));
    credential_env_changes(&keeper).await;
    let after = helper_template_of(&helper_entry(&keeper), &main_now(&keeper));
    assert_ne!(after, before);
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    ticks_for(&keeper, &door, 3).await;
    assert_eq!(
        helper_proofs(&keeper).len(),
        1,
        "no entry without its Job's end"
    );
    // The view holds the keeper's rule: the verdict of the template before
    // keeps nothing.
    let (state, because) = helper_view(&keeper);
    assert_eq!(
        state,
        tenir_keeper::state::WorkloadState::Unmet,
        "{because}"
    );
    assert!(
        because.contains(tenir_keeper::state::PROVEN_AGAIN) && because.contains(&after),
        "{because}"
    );
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    tick_until(&keeper, &door, 20, |k| helper_proofs(k).len() == 2).await;
    assert_eq!(
        templates(&keeper).iter().filter(|t| **t == after).count(),
        1
    );
    ticks_for(&keeper, &door, 1).await;
    assert_eq!(
        helper_view(&keeper).0,
        tenir_keeper::state::WorkloadState::Kept
    );
    assert_eq!(proof_starts(&tries), 2);
}

/// Going back to an earlier version whose verdict names another template
/// than the one it serves with is no verdict of it, a name an image gives
/// being had by another form of the image once the first was dropped: it
/// is proven once it serves. The keeper restarts before the going back, so
/// that nothing of the proof it ran before is in memory. Fails when any
/// verdict under the stem is taken.
#[tokio::test(flavor = "multi_thread")]
async fn going_back_holds_to_a_verdict_of_the_same_template() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    let first = helper_entry(&keeper);
    let v1 = first.version_name().unwrap().to_string();
    let stem = tenir_keeper::agent_proof::stem(&first);
    *door.actors.lock().unwrap() = Some(BTreeMap::new());
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *door.actors.lock().unwrap() = Some(BTreeMap::from([(
        "growth".to_owned(),
        vec![helper_template(&keeper, &v1)],
    )]));
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    prove_as(&tries, "release-helper", None);
    // v1's verdict, as if it were of another form under the same name.
    let main = main_now(&keeper);
    let (path, text) = main
        .files
        .iter()
        .find(|(p, _)| p.contains(&stem))
        .map(|(p, t)| (p.clone(), String::from_utf8(t.clone()).unwrap()))
        .expect("v1's verdict on main");
    let template = helper_template_of(&first, &main);
    assert!(text.contains(&template), "{text}");
    owner_changes(
        &keeper.host,
        Files::from([(
            path,
            Some(
                text.replace(&template, "release-helper-0a0b0c0d")
                    .into_bytes(),
            ),
        )]),
    )
    .await;
    drop(keeper);
    let keeper = reopened(&dir, &door, &tries);
    owner_edits(&keeper, |t| t.replace("sha256:5ce1a3c5", "sha256:4be1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 3).await;
    assert_eq!(helper_entry(&keeper).version_name().unwrap().as_str(), v1);
    assert_eq!(proven_versions(&tries), [v1]);
    prove_as(&tries, "release-helper", Some(remembered("ppppp")));
    tick_until(&keeper, &door, 20, |k| {
        helper_proofs(k)
            .iter()
            .filter(|(id, _)| id.starts_with(&stem))
            .count()
            == 2
    })
    .await;
}

/// The agent's last scenario taken away while its new version's proof runs
/// beside, by a keeper that restarted and remembers nothing of that proof:
/// its Job ends all the same, and the switch follows the trial. Fails when
/// the Job is ended only from memory, and holds the platform's one place
/// for proofs until its deadline.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_the_last_scenario_taken_away_ends_the_proof_beside() {
    let record = all_serving();
    let door = Door::default();
    let dir = TempDir::new().unwrap();
    let (keeper, tries) = helper_kept(&dir, &record, &door).await;
    owner_edits(&keeper, helper_image("5ce1a3c5")).await;
    tick_until(&keeper, &door, 20, |_| starts(&tries) == 1).await;
    *tries.seen.lock().unwrap() = Some(started_in(900));
    tick_until(&keeper, &door, 20, |_| proof_starts(&tries) == 2).await;
    assert_eq!(proven_versions(&tries), ["v5ce1a3c5".to_owned()]);
    drop(keeper);
    let keeper = reopened(&dir, &door, &tries);
    owner_changes(
        &keeper.host,
        Files::from([(
            "workloads/growth/release-helper/scenarios/remember/scenario.yaml".to_owned(),
            None,
        )]),
    )
    .await;
    let statuses = tick_until(&keeper, &door, 20, |k| helper_entry(k).next.is_none()).await;
    assert_eq!(opened_titles(&statuses), [helper_switch("v5ce1a3c5")]);
    assert!(proven_versions(&tries).is_empty(), "its Job is gone");
    assert_eq!(proof_starts(&tries), 2);
}

/// The keeper's own reads of the cluster's issuer of service account
/// tokens, as the door trusts it.
mod issuer {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use tenir_githost::NewChange;
    use tenir_keeper::issuer::ReadIssuer;

    use super::*;

    /// The issuer an API server names that keeps no Kubernetes default.
    const OWN: &str = "https://issuer.example.com/v1/projects/acme/locations/z/clusters/lab";
    /// Why a read fails, as the cluster's reader says it.
    const REFUSED: &str = "the API server answered 403 for /.well-known/openid-configuration";

    /// A reader that answers from a script, its last answer over again once
    /// the script is done, and counts the reads.
    struct Script {
        answers: Mutex<VecDeque<Result<String, String>>>,
        last: Mutex<Result<String, String>>,
        reads: Mutex<usize>,
    }

    impl Script {
        fn new(answers: &[Result<&str, &str>]) -> Arc<Self> {
            Arc::new(Script {
                answers: Mutex::new(
                    answers
                        .iter()
                        .map(|a| a.map(str::to_owned).map_err(str::to_owned))
                        .collect(),
                ),
                last: Mutex::new(Err("not read".into())),
                reads: Mutex::new(0),
            })
        }

        fn reads(&self) -> usize {
            *self.reads.lock().unwrap()
        }
    }

    impl ReadIssuer for Script {
        fn read(&self) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
            *self.reads.lock().unwrap() += 1;
            let mut last = self.last.lock().unwrap();
            if let Some(next) = self.answers.lock().unwrap().pop_front() {
                *last = next;
            }
            let answer = last.clone();
            Box::pin(async move { answer })
        }
    }

    /// The fixture's platform with every component the agents need but the
    /// door, and no agent placed: what the door's install comes after.
    fn before_the_door() -> Snapshot {
        let record = placed(&[]);
        let mut platform = record.platforms[&lab()].clone();
        platform.components.retain(|c| c.pack.as_str() != "door");
        let files =
            tenir_keeper::execute::platform_files(&record, &lab(), &packs(), &platform).unwrap();
        with(&record, &files)
    }

    /// A cluster whose workloads are ready, and whose Agent Substrate's
    /// router runs the list the record gives it.
    #[derive(Clone)]
    struct Listed(String);

    impl tenir_keeper::checks::platform::Probe for Listed {
        async fn for_models(
            &self,
            _: &tenir_cluster::for_models::Asked,
        ) -> Result<tenir_cluster::for_models::Seen, String> {
            Err("no model is planned here".into())
        }
        async fn workload(
            &self,
            _: tenir_packs::model::WorkloadKind,
            _: &str,
            _: &str,
        ) -> Result<Option<tenir_keeper::checks::platform::Workload>, String> {
            Ok(Some(tenir_keeper::checks::platform::Workload {
                wanted: 2,
                ready: 2,
                images: Vec::new(),
                pre_stop_sleeps: BTreeMap::new(),
            }))
        }
        async fn missing_crds(&self, _: &[String]) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        async fn trust_bundles(&self, _: &str) -> Result<usize, String> {
            Ok(1)
        }
        async fn http(
            &self,
            _: &str,
            _: &str,
            _: u16,
            _: &str,
        ) -> Result<Result<(u16, String), String>, String> {
            Ok(Ok((200, String::new())))
        }
        async fn deployment_args(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Option<tenir_keeper::checks::platform::ArgsRolled>, String> {
            let args = vec![
                "router".to_owned(),
                format!("--ingress-allowed-spiffe-ids={}", self.0),
            ];
            Ok(Some(tenir_keeper::checks::platform::ArgsRolled {
                template: Some(args.clone()),
                pods: vec![("atenet-router-5c8d-a".into(), Some(args))],
                rolling: None,
                stalled: None,
            }))
        }
        async fn job(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Option<tenir_keeper::checks::platform::JobState>, String> {
            Ok(Some(tenir_keeper::checks::platform::JobState::Complete))
        }
        async fn canary(&self) -> Result<Result<String, String>, String> {
            Ok(Ok("the canary started".into()))
        }
        async fn objects(
            &self,
            _: &str,
        ) -> Result<Vec<tenir_keeper::checks::platform::LiveObject>, String> {
            Ok(Vec::new())
        }
        async fn pools(
            &self,
            _: &str,
        ) -> Result<Vec<tenir_keeper::checks::platform::PoolState>, String> {
            Ok(Vec::new())
        }
        async fn rolls(
            &self,
            _: &str,
        ) -> Result<Vec<(String, tenir_keeper::checks::platform::RollState)>, String> {
            Ok(Vec::new())
        }
    }

    type Reading = Keeper<
        LocalHost,
        GitDir,
        tenir_keeper::NoEngine,
        tenir_keeper::checks::platform::PlatformChecks<Listed>,
    >;

    fn reading(host: LocalHost, script: &Arc<Script>) -> Reading {
        let source = GitDir(host.repository().to_owned());
        let head = std::process::Command::new("git")
            .arg("-C")
            .arg(host.repository())
            .args(["show", "main:platform/lab/platform.yaml"])
            .output()
            .unwrap();
        let platform: tenir_record::Platform =
            serde_saphyr::from_str(&String::from_utf8(head.stdout).unwrap()).unwrap();
        let list = match &platform
            .components
            .iter()
            .find(|c| c.pack.as_str() == "agent-substrate")
            .unwrap()
            .parameters["routerIdentities"]
        {
            tenir_record::platform::Parameter::Text(list) => list.clone(),
            other => panic!("{other:?}"),
        };
        let mut checks = tenir_keeper::checks::platform::PlatformChecks::new(Listed(list));
        checks.attempts = 1;
        checks.pause = std::time::Duration::ZERO;
        let script: Arc<dyn ReadIssuer> = script.clone();
        Keeper::new(lab(), host, source, packs())
            .with_trials(Arc::new(NoAgentWraps))
            .with(tenir_keeper::NoEngine, checks, inputs())
            .with_issuers(script)
    }

    async fn open(host: &LocalHost) -> Vec<tenir_githost::ChangeStatus> {
        host.all_open_changes().await.unwrap()
    }

    fn body(dir: &TempDir, number: u64) -> String {
        let text = std::fs::read_to_string(dir.path().join("pulls").join(format!("{number}.json")))
            .unwrap();
        let pull: serde_json::Value = serde_json::from_str(&text).unwrap();
        pull["body"].as_str().unwrap().to_owned()
    }

    /// A file as the branch of a pull request holds it.
    fn on_branch(host: &LocalHost, branch: &str, path: &str) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(host.repository())
            .args(["show", &format!("{branch}:{path}")])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Moves main one commit past every open pull request, as a person's
    /// change does.
    async fn move_main(host: &LocalHost) {
        let change = host
            .open_change_as(
                NewChange {
                    branch: "notes".into(),
                    title: "A note".into(),
                    body: String::new(),
                    files: BTreeMap::from([(
                        "NOTES.md".to_owned(),
                        Some(b"A person's note.\n".to_vec()),
                    )]),
                },
                "alice",
            )
            .unwrap();
        let head = open(host)
            .await
            .into_iter()
            .find(|c| c.change.number == change.number)
            .unwrap()
            .head;
        host.move_main(&head).unwrap();
        host.close(&change).unwrap();
    }

    #[tokio::test]
    async fn the_keeper_reads_the_issuer_and_gives_it_to_the_door_it_installs() {
        let record = before_the_door();
        let dir = TempDir::new().unwrap();
        let host = host_gated(&dir, &record, Gate::Pending);
        let script = Script::new(&[Err(REFUSED), Ok(OWN), Err("no answer within 5s")]);
        let keeper = reading(host, &script);

        // The first read fails: no door is installed, and each agent says
        // why it waits, with the read's reason.
        let status = keeper.tick().await;
        assert!(!matches!(status, Status::Opened { .. }), "{status:?}");
        assert_eq!(script.reads(), 1);
        assert_eq!(pulls(&dir), 0);
        let said = keeper.agents_said();
        let why = &said[&workload("growth/notes")];
        assert!(
            why.starts_with("it waits for the door: the keeper could not read which issuer")
                && why.contains(REFUSED),
            "{why}"
        );

        // The read gives an issuer of the cluster's own: the door's install
        // carries it, and says so.
        let status = keeper.tick().await;
        let Status::Opened { change, title } = status else {
            panic!("the door's install opens: {status:?}");
        };
        assert!(title.contains("door"), "{title}");
        let opened = open(&keeper.host).await;
        let branch = opened
            .iter()
            .find(|c| c.change.number == change)
            .unwrap()
            .change
            .branch
            .clone();
        assert!(branch.starts_with("tenir/install-door-"), "{branch}");
        let platform = on_branch(&keeper.host, &branch, "platform/lab/platform.yaml");
        assert!(
            platform.contains(&format!("serviceAccountIssuer: {OWN}")),
            "{platform}"
        );
        let words = body(&dir, change);
        assert!(
            words.contains(&format!(
                "The door trusts the pod tokens of the issuer {OWN}"
            )),
            "{words}"
        );

        // The read fails again while main moved past the install: the keeper
        // plans with the issuer it read, and builds the install again on
        // main with it. Nothing else opens or closes.
        move_main(&keeper.host).await;
        let status = keeper.tick().await;
        assert_eq!(script.reads(), 3);
        assert!(
            matches!(status, Status::Rebuilt { change: c, .. } if c == change),
            "{status:?}"
        );
        let platform = on_branch(&keeper.host, &branch, "platform/lab/platform.yaml");
        assert!(
            platform.contains(&format!("serviceAccountIssuer: {OWN}")),
            "{platform}"
        );
        assert!(
            on_branch(&keeper.host, &branch, "NOTES.md").contains("A person's note"),
            "built on main as it is"
        );
        assert_eq!(pulls(&dir), 2, "the door's install and the person's note");
        assert_eq!(
            open(&keeper.host)
                .await
                .iter()
                .map(|c| c.change.number)
                .collect::<Vec<_>>(),
            [change]
        );
    }

    #[tokio::test]
    async fn a_door_install_main_moved_past_waits_for_a_first_read_for_a_time() {
        let record = before_the_door();
        let dir = TempDir::new().unwrap();
        // A keeper that read the issuer opened the door's install.
        let first = reading(
            host_gated(&dir, &record, Gate::Pending),
            &Script::new(&[Ok(OWN)]),
        );
        let Status::Opened { change, .. } = first.tick().await else {
            panic!("the door's install opens");
        };
        drop(first);
        // A new keeper, as after a restart, whose reads fail, while main
        // moved past the pull request.
        let host = LocalHost::open(
            dir.path(),
            "tenir[bot]",
            Identity {
                name: "tenir[bot]".into(),
                email: "tenir@example.test".into(),
            },
            Box::new(|_| Gate::Pending),
        )
        .unwrap();
        move_main(&host).await;
        let failing = Script::new(&[Err(REFUSED)]);
        let restarted = reading(host, &failing);
        for _ in 0..2 {
            let status = restarted.tick().await;
            let Status::AwaitingIssuer { change: c, why, .. } = &status else {
                panic!("the install waits for the issuer: {status:?}");
            };
            assert_eq!(*c, change);
            assert!(
                why.starts_with("it waits until the keeper can read which issuer")
                    && why.contains("m more at most")
                    && why.contains(REFUSED),
                "{why}"
            );
            assert!(
                open(&restarted.host)
                    .await
                    .iter()
                    .any(|c| c.change.number == change)
            );
        }
        // Past the wait, it is caught up as any other: the plan holds the
        // door, so it is closed, and the rest of the platform moves.
        let mut released = reading(
            LocalHost::open(
                dir.path(),
                "tenir[bot]",
                Identity {
                    name: "tenir[bot]".into(),
                    email: "tenir@example.test".into(),
                },
                Box::new(|_| Gate::Pending),
            )
            .unwrap(),
            &Script::new(&[Err(REFUSED)]),
        );
        released.issuer_within = std::time::Duration::ZERO;
        let status = released.tick().await;
        assert!(
            !matches!(status, Status::AwaitingIssuer { .. }),
            "{status:?}"
        );
        assert!(
            !open(&released.host)
                .await
                .iter()
                .any(|c| c.change.number == change),
            "closed as one the record no longer leads to"
        );
        // Released, it recorded no decline: once a read works, the install
        // opens again.
        let reading_again = reading(
            LocalHost::open(
                dir.path(),
                "tenir[bot]",
                Identity {
                    name: "tenir[bot]".into(),
                    email: "tenir@example.test".into(),
                },
                Box::new(|_| Gate::Pending),
            )
            .unwrap(),
            &Script::new(&[Ok(OWN)]),
        );
        let status = reading_again.tick().await;
        let Status::Opened {
            change: again,
            title,
        } = status
        else {
            panic!("the door's install opens again: {status:?}");
        };
        assert_ne!(again, change);
        assert!(title.contains("door"), "{title}");
    }

    #[tokio::test]
    async fn a_door_install_main_moved_past_on_a_record_with_no_agent_does_not_wait() {
        let record = before_the_door();
        let dir = TempDir::new().unwrap();
        let first = reading(
            host_gated(&dir, &record, Gate::Pending),
            &Script::new(&[Ok(OWN)]),
        );
        let Status::Opened { change, .. } = first.tick().await else {
            panic!("the door's install opens");
        };
        // A person takes the last agents away, which moves main past the
        // install, and the keeper restarts.
        let agents: Vec<String> = record
            .workloads
            .iter()
            .filter(|(_, dir)| {
                dir.workload.workload_type == tenir_record::charter::WorkloadType::Agent
            })
            .map(|(w, _)| format!("workloads/{}/{}/", w.team, w.name))
            .collect();
        assert!(!agents.is_empty());
        let removed: tenir_githost::Files = record
            .files
            .keys()
            .filter(|path| agents.iter().any(|a| path.starts_with(a.as_str())))
            .map(|path| (path.clone(), None))
            .collect();
        let taken = first
            .host
            .open_change_as(
                NewChange {
                    branch: "no-agents".into(),
                    title: "Take the agents away".into(),
                    body: String::new(),
                    files: removed,
                },
                "alice",
            )
            .unwrap();
        let head = open(&first.host)
            .await
            .into_iter()
            .find(|c| c.change.number == taken.number)
            .unwrap()
            .head;
        first.host.move_main(&head).unwrap();
        first.host.close(&taken).unwrap();
        drop(first);
        let never = Script::new(&[Err(REFUSED)]);
        let restarted = reading(
            LocalHost::open(
                dir.path(),
                "tenir[bot]",
                Identity {
                    name: "tenir[bot]".into(),
                    email: "tenir@example.test".into(),
                },
                Box::new(|_| Gate::Pending),
            )
            .unwrap(),
            &never,
        );
        let status = restarted.tick().await;
        assert_eq!(never.reads(), 0, "no door is wanted, so nothing is read");
        assert!(
            !matches!(status, Status::AwaitingIssuer { .. }),
            "{status:?}"
        );
        assert!(
            !open(&restarted.host)
                .await
                .iter()
                .any(|c| c.change.number == change),
            "caught up and closed as one the record no longer leads to: {status:?}"
        );
    }

    #[tokio::test]
    async fn an_upgrade_of_a_door_in_place_is_caught_up_while_the_issuer_cannot_be_read() {
        let record = placed(&[]);
        let dir = TempDir::new().unwrap();
        let host = host_gated(&dir, &record, Gate::Pending);
        // Tenir's pull request of an upgrade of the door, which the record
        // no longer leads to, behind main.
        let upgrade = host
            .open_change_as(
                NewChange {
                    branch: "tenir/upgrade-door-v1-0-1-door".into(),
                    title: "Move door to v1.0.1: the door step".into(),
                    body: String::new(),
                    files: BTreeMap::from([(
                        "platform/lab/platform.yaml".to_owned(),
                        Some(
                            [
                                record.files["platform/lab/platform.yaml"].as_slice(),
                                b"# The door moves.\n",
                            ]
                            .concat(),
                        ),
                    )]),
                },
                "tenir[bot]",
            )
            .unwrap();
        move_main(&host).await;
        let keeper = reading(host, &Script::new(&[Err(REFUSED)]));
        let status = keeper.tick().await;
        assert!(
            !matches!(status, Status::AwaitingIssuer { .. }),
            "{status:?}"
        );
        assert!(
            !open(&keeper.host)
                .await
                .iter()
                .any(|c| c.change.number == upgrade.number),
            "{status:?}"
        );
    }

    #[tokio::test]
    async fn a_platform_with_no_agent_never_reads_the_issuer() {
        let mut record = placed(&[]);
        record.workloads.retain(|_, dir| {
            dir.workload.workload_type != tenir_record::charter::WorkloadType::Agent
        });
        let mut platform = record.platforms[&lab()].clone();
        platform.components.retain(|c| c.pack.as_str() != "door");
        platform.agents.clear();
        let files =
            tenir_keeper::execute::platform_files(&record, &lab(), &packs(), &platform).unwrap();
        let mut all = record.files.clone();
        all.retain(|path, _| !path.starts_with("workloads/"));
        let (stripped, _) = Snapshot::from_files(all);
        let record = with(&stripped, &files);
        assert!(!tenir_keeper::plan::may_want_door(&record, &lab()));
        let dir = TempDir::new().unwrap();
        let script = Script::new(&[Err(REFUSED)]);
        let keeper = reading(host_gated(&dir, &record, Gate::Pending), &script);
        keeper.tick().await;
        assert_eq!(script.reads(), 0);
    }
}
