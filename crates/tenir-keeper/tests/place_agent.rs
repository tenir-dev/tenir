// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper places an accepted agent: one change for each agent, with its
//! file and its team's session driver, and no image wrapped. An agent that
//! is no longer accepted comes off the same way. Nothing here runs on a
//! cluster.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use tempfile::TempDir;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost};
use tenir_keeper::Status;
use tenir_keeper::branch::Closed;
use tenir_keeper::declare::Declaration;
use tenir_keeper::materialise::{agent_placed_as_accepted, materialise};
use tenir_keeper::trial::{Progress, Trials, Wrap};
use tenir_record::{Name, Snapshot};

/// A trial runner that must never be asked to wrap: an agent's image is run
/// as it is.
struct NoWraps;

impl Trials for NoWraps {
    fn wrap<'a>(
        &'a self,
        key: &'a str,
        _image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = Wrap> + Send + 'a>> {
        panic!("{key}: an agent's image is not wrapped")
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
        panic!("no trial here")
    }

    fn clean<'a>(
        &'a self,
        _declaration: &'a Declaration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/agents-placed")
}

fn record() -> Snapshot {
    let (record, errors) = Snapshot::from_dir(&root()).expect("readable");
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

fn host(dir: &TempDir, record: &Snapshot) -> LocalHost {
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
        Box::new(|_| Gate::Passed),
    )
    .unwrap()
}

async fn next(host: &LocalHost, record: &Snapshot) -> Option<Status> {
    let lab = Name::new("lab").unwrap();
    let packs = tenir_packs::Index::builtin().unwrap();
    materialise(
        host,
        &NoWraps,
        record,
        &lab,
        &record.platforms[&lab],
        &packs,
        "tenir/",
        &Closed::default(),
    )
    .await
    .unwrap()
}

fn opened(status: Option<Status>) -> (u64, String) {
    match status {
        Some(Status::Opened { change, title }) => (change, title),
        other => panic!("a change was to be opened: {other:?}"),
    }
}

/// The record, with the agents placed that its platform file lists.
fn placed(list: &[&str]) -> Snapshot {
    let base = record();
    let mut files = base.files.clone();
    let platform = files.get_mut("platform/lab/platform.yaml").unwrap();
    let text = String::from_utf8(platform.clone()).unwrap();
    let mut text = text.split("agents:").next().unwrap().trim_end().to_owned();
    let images = [
        (
            "claims/intake",
            "ghcr.io/acme/agents/intake@sha256:c4e6a8b0d2f4a6c8e0b2d4f6a8c0e2b4d6f8a0c2e4b6d8f0a2c4e6b8d0f2a4c6",
        ),
        (
            "growth/notes",
            "ghcr.io/acme/agents/notes@sha256:7a1c3e5f90b2d4f6a8c0e1b3d5f7092a4c6e8f0b1d3f5a7c9e0b2d4f6a8c1e3f",
        ),
        (
            "growth/release-helper",
            "ghcr.io/acme/agents/release-helper@sha256:4be1a3c5d7e9f0b2c4d6e8f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e3f5a7b9",
        ),
    ];
    if !list.is_empty() {
        text.push_str("\nagents:");
        for (workload, image) in images.iter().filter(|(w, _)| list.contains(w)) {
            text.push_str(&format!("\n  - workload: {workload}\n    image: {image}"));
        }
    }
    text.push('\n');
    *platform = text.into_bytes();
    let (record, errors) = Snapshot::from_files(files.clone());
    assert!(errors.is_empty(), "{errors:#?}");
    // The record holds the generated tree of its own state, as a kept one does.
    let lab = Name::new("lab").unwrap();
    let packs = tenir_packs::Index::builtin().unwrap();
    let tree = tenir_packs::render::render(&record, &lab, &packs, &tenir_packs::render::ArgoCd)
        .unwrap_or_else(|e| panic!("{e:#?}"));
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), bytes);
    }
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    record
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
    // file, and the team's session driver with its first agent.
    assert_eq!(
        paths(&host, titles[2].0).await,
        [
            "platform/lab/apps/growth/release-helper.yaml",
            "platform/lab/platform.yaml",
            "platform/lab/system/tenir-credentials/policy.yaml",
            "platform/lab/system/tenir-credentials/restart.yaml",
            "platform/lab/system/tenir-runs-growth/namespace.yaml",
            "platform/lab/system/tenir-runs-growth/scenario.yaml",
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
    assert!(next(&host, &record).await.is_none());
    let lab = Name::new("lab").unwrap();
    let platform = &record.platforms[&lab];
    for placed in &platform.agents {
        let dir = &record.workloads[&placed.workload];
        assert!(agent_placed_as_accepted(placed, &dir.workload));
    }
}

#[tokio::test]
async fn an_agent_that_is_no_longer_accepted_comes_off_with_its_driver() {
    let dir = TempDir::new().unwrap();
    // Claims' only agent is placed and its file is gone from the record.
    let kept = placed(&["claims/intake", "growth/notes", "growth/release-helper"]);
    let host = host(&dir, &kept);
    let mut files = kept.files.clone();
    files.retain(|path, _| !path.starts_with("workloads/claims/intake/"));
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    let (number, title) = opened(next(&host, &record).await);
    assert_eq!(title, "Take claims/intake off lab");
    let touched = paths(&host, number).await;
    // Its file, its team's driver and namespace go; the platform file loses
    // the entry. Growth's driver is not touched.
    assert!(touched.contains(&"platform/lab/platform.yaml".to_owned()));
    for gone in [
        "platform/lab/apps/claims/intake.yaml",
        "platform/lab/system/tenir-runs-claims/session-driver.yaml",
        "platform/lab/system/tenir-runs-claims/scenario.yaml",
        "platform/lab/system/tenir-runs-claims/namespace.yaml",
    ] {
        assert!(touched.contains(&gone.to_owned()), "{gone}");
    }
    assert!(
        !touched.iter().any(|p| p.contains("tenir-runs-growth")),
        "{:#?}",
        touched
    );
}
