// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::Request;
use tempfile::TempDir;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost, NewChange};
use tenir_keeper::r#loop::router;
use tenir_keeper::{GitDir, Keeper, Shared, Status};
use tenir_packs::Index;
use tenir_record::{Name, RecordPath};
use tower::ServiceExt;

fn tree(name: &str) -> Files {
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees")
        .join(name);
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

fn host(dir: &TempDir, name: &str) -> LocalHost {
    LocalHost::create(
        dir.path(),
        &tree(name),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Pending),
    )
    .unwrap()
}

fn keeper(host: LocalHost) -> Keeper<LocalHost, GitDir> {
    let source = GitDir(host.repository().to_owned());
    Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
}

#[tokio::test]
async fn a_valid_record_with_nothing_open_starts_the_plan() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(host(&dir, "lab"));
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title == "Install tenir-workers v1.0.1: the pool step"),
        "{status:?}"
    );
}

#[tokio::test]
async fn an_invalid_record_stops_everything() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(host(&dir, "broken"));
    let Status::Invalid { errors, .. } = keeper.tick().await else {
        panic!("not invalid");
    };
    assert!(!errors.is_empty());
}

#[tokio::test]
async fn a_held_charter_stops_every_change() {
    let dir = TempDir::new().unwrap();
    let keeper = keeper(host(&dir, "held"));
    assert_eq!(
        keeper.tick().await,
        Status::Held {
            cluster: "lab".into()
        }
    );
    let platform = RecordPath::parse("platform/lab/platform.yaml").unwrap();
    assert!(
        keeper
            .host
            .open_changes(&platform)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_restarted_keeper_finds_the_change_under_way() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir, "lab");
    let mut files = BTreeMap::new();
    let platform = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/lab/platform/lab/platform.yaml"),
    )
    .unwrap();
    let mut changed = platform.clone();
    changed.extend_from_slice(b"# under way\n");
    files.insert("platform/lab/platform.yaml".to_owned(), Some(changed));
    let opened = host
        .open_change(NewChange {
            branch: "tenir/build-1".into(),
            title: "Build: Agent Substrate".into(),
            body: String::new(),
            files,
        })
        .await
        .unwrap();
    let first = keeper(host);
    assert!(
        matches!(first.tick().await, Status::Waiting { change, .. } if change == opened.number)
    );
    drop(first);

    let again = LocalHost::open(
        dir.path(),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let restarted = keeper(again);
    assert!(
        matches!(restarted.tick().await, Status::Waiting { change, .. } if change == opened.number)
    );
    let platform = RecordPath::parse("platform/lab/platform.yaml").unwrap();
    assert_eq!(
        restarted.host.open_changes(&platform).await.unwrap().len(),
        1,
        "no second change"
    );
}

#[tokio::test]
async fn the_endpoints_report_the_last_tick() {
    let shared = Shared::new("lab");
    shared
        .record(Status::Held {
            cluster: "lab".into(),
        })
        .await;
    let app = router(shared.clone());
    let status = app
        .clone()
        .oneshot(Request::get("/status").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = axum::body::to_bytes(status.into_body(), 1 << 20)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["ticks"], 1);
    assert_eq!(json["last"]["status"], "held");
    let metrics = app
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let text = String::from_utf8(
        axum::body::to_bytes(metrics.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        text.contains("tenir_keeper_state{cluster=\"lab\",state=\"held\"} 1"),
        "{text}"
    );
}

#[tokio::test]
async fn the_read_endpoints_give_what_the_last_tick_saw() {
    let dir = TempDir::new().unwrap();
    let mut files = tree("materialised");
    let entry = "changelog/lab/20261120t070003-build.yaml";
    files.insert(entry.into(), tree("lab")[entry].clone());
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let keeper = keeper(host);
    let opened = keeper
        .host
        .open_change_as(
            NewChange {
                branch: "declare/growth/notes".into(),
                title: "Declare growth/notes".into(),
                body: String::new(),
                files: [(
                    "workloads/growth/notes/workload.yaml".to_owned(),
                    Some(b"kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n".to_vec()),
                )]
                .into(),
            },
            "alice",
        )
        .unwrap();
    keeper.tick().await;
    let shared = Shared::new("lab");
    shared
        .record_views(keeper.last_views().expect("the tick's views"))
        .await;
    let app = router(shared.clone());
    let get = |path: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert!(
                response.status().is_success(),
                "{path}: {}",
                response.status()
            );
            let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        }
    };
    let workloads = get("/workloads").await;
    assert!(
        workloads
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["workload"] == "growth/release-notes"),
        "{workloads}"
    );
    let platform = get("/platform").await;
    assert_eq!(platform["cluster"], "lab");
    assert!(
        platform["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "ax"),
        "{platform}"
    );
    let changes = get("/changes").await;
    assert_eq!(changes[0]["number"], opened.number);
    assert_eq!(changes[0]["author"], "alice");
    let changelog = get("/changelog").await;
    assert_eq!(changelog[0]["id"], "20261120t070003-build", "{changelog}");
    assert!(changelog[0]["summary"].is_string());
    let decisions = get("/decisions").await;
    assert!(decisions.is_array(), "{decisions}");
    // The matters are for the Slack process and the console alone, each by
    // its token: tests/callers.rs.
    let matters = tenir_keeper::matters::router(
        shared.clone(),
        tenir_keeper::callers::Callers::new(Some("slack-to-keeper"), None),
    )
    .oneshot(
        Request::get("/matters")
            .header("authorization", "Bearer slack-to-keeper")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    let body = axum::body::to_bytes(matters.into_body(), 1 << 20)
        .await
        .unwrap();
    let listing: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(listing["cluster"], "lab", "{listing}");
    assert!(listing["channels"].is_array(), "{listing}");
    assert!(listing["matters"].is_array(), "{listing}");
}

/// A person's pull request on a branch named as Tenir names its own is not
/// Tenir's to merge, even once the gate has passed it.
#[tokio::test]
async fn a_person_s_pull_request_on_a_branch_with_tenir_s_prefix_is_not_merged() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &tree("lab"),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let mut platform = tree("lab")["platform/lab/platform.yaml"].clone().unwrap();
    platform.extend_from_slice(b"# alice was here\n");
    let opened = host
        .open_change_as(
            NewChange {
                branch: "tenir/propose/agent-substrate-install".into(),
                title: "Install Agent Substrate".into(),
                body: String::new(),
                files: [("platform/lab/platform.yaml".to_owned(), Some(platform))].into(),
            },
            "alice",
        )
        .unwrap();
    let keeper = keeper(host);
    let status = keeper.tick().await;
    assert!(!matches!(status, Status::Merged { .. }), "{status:?}");
    assert_eq!(
        keeper.host.change(&opened).await.unwrap().state,
        tenir_githost::State::Open,
        "alice's pull request stays open"
    );
}

/// `/status` asks for no sign-in, and a tick's error can quote what a
/// command or a server answered: what it serves passes the secret filter.
#[tokio::test]
async fn status_shows_no_secret_that_a_tick_s_error_quotes() {
    // A fake token in GitHub's format, split so that secret scanners skip it.
    let token = concat!("ghs_", "16C7e42F292c6912E7710c838347Ae178B4a");
    let shared = Shared::new("lab");
    shared
        .record(Status::Failed {
            error: format!("git push: remote: invalid credentials for {token}"),
        })
        .await;
    let status = router(shared)
        .oneshot(Request::get("/status").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = String::from_utf8(
        axum::body::to_bytes(status.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!body.contains(token), "{body}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["last"]["status"], "failed");
    assert!(
        json["last"]["error"].as_str().unwrap().contains("git push"),
        "{body}"
    );
}

/// The record has an agent, and the platform the settings of tasks alone:
/// the keeper opens Agent Substrate's settings change first, with no change
/// marker. A person who closes it declines it as a component's change: the
/// record takes the decline, and the rest of the plan waits on it, as the
/// status says.
#[tokio::test]
async fn a_platform_s_new_settings_come_first_and_a_closed_one_holds_the_plan() {
    // The tree's generated files, as its sources render them now.
    let mut files = tree("agents");
    files.retain(|path, _| {
        !(path.starts_with("platform/lab/system/") || path == "platform/lab/REBUILD.md")
    });
    let (record, errors) = tenir_record::Snapshot::from_files(
        files
            .iter()
            .filter_map(|(path, bytes)| Some((path.clone(), bytes.clone()?)))
            .collect(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
    let generated = tenir_packs::render::render(
        &record,
        &Name::new("lab").unwrap(),
        &Index::builtin().unwrap(),
        &tenir_packs::render::ArgoCd,
    )
    .unwrap();
    for (path, bytes) in generated.files {
        files.insert(path.to_string(), Some(bytes));
    }
    let dir = TempDir::new().unwrap();
    let keeper = keeper(
        LocalHost::create(
            dir.path(),
            &files,
            "tenir[bot]",
            Identity {
                name: "tenir[bot]".into(),
                email: "tenir@example.test".into(),
            },
            Box::new(|_| Gate::Pending),
        )
        .unwrap(),
    );
    let status = keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title == "Change agent-substrate's settings on lab"),
        "{status:?}"
    );
    let platform = RecordPath::parse("platform/lab/platform.yaml").unwrap();
    let open = keeper.host.open_changes(&platform).await.unwrap();
    assert_eq!(open.len(), 1, "{open:#?}");
    let branch = open[0].change.branch.clone();
    assert!(branch.contains("settings-agent-substrate-"), "{branch}");
    let shown = std::process::Command::new("git")
        .arg("-C")
        .arg(keeper.host.repository())
        .args(["show", &format!("{branch}:platform/lab/platform.yaml")])
        .output()
        .unwrap();
    assert!(shown.status.success());
    let text = String::from_utf8(shown.stdout).unwrap();
    for wanted in [
        "spiffe://cluster.local/ns/tenir-door/sa/door",
        "agentTeams: growth",
        "globalViewers: system:serviceaccount:tenir-system:tenir-keeper",
    ] {
        assert!(text.contains(wanted), "{wanted} in {text}");
    }
    assert!(!text.contains("change:"), "no change marker: {text}");
    // Declined: nothing of the plan opens, and the status says why.
    keeper.host.close(&open[0].change).unwrap();
    let status = keeper.tick().await;
    match &status {
        Status::Declined {
            title, way_back, ..
        } => {
            assert_eq!(title, "Change agent-substrate's settings on lab");
            assert!(
                way_back.contains("wait on it, with every other change of the plan"),
                "{way_back}"
            );
            assert!(
                way_back.contains("the router would not admit the door"),
                "{way_back}"
            );
        }
        other => panic!("{other:?}"),
    }
    let open = keeper.host.all_open_changes().await.unwrap();
    assert!(
        open.iter()
            .all(|c| c.title == "Change agent-substrate's settings: declined"),
        "{open:#?}"
    );
}
