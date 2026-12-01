// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper keeps the gate on main. Its host here is a stand-in whose
//! check passes every pull request, as a forged check run would, and that
//! lets anyone push to main; its Argo CD is a stand-in that applies the
//! commit the keeper pins it to. The keeper judges each commit on main
//! with the gate itself: a commit that did not pass is not applied and a
//! decision opens, one that passed is applied, and the cluster stays on the
//! last commit that passed until main passes again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, Target};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{ChangeRef, Files, Gate, GitHost, NewChange};
use tenir_keeper::accepted::{Judge, cause};
use tenir_keeper::{GitDir, Keeper, NoChecks, Status};
use tenir_packs::Index;
use tenir_record::{Name, Snapshot};

fn tree(root: &Path) -> Files {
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

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// The files of a gate case's head, laid over its base.
fn case(name: &str) -> Files {
    tree(&fixtures().join("gate").join(name).join("head"))
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.test"),
    }
}

/// Argo CD, as the keeper sees it: two applications that apply the commit
/// they are pinned to.
#[derive(Clone, Default)]
struct Argo {
    at: Arc<Mutex<BTreeMap<String, String>>>,
    pins: Arc<Mutex<Vec<(String, String)>>>,
}

impl Argo {
    fn pinned_to(revision: &str) -> Self {
        let argo = Self::default();
        for app in ["tenir-system", "tenir-apps"] {
            argo.at
                .lock()
                .unwrap()
                .insert(app.into(), revision.to_owned());
        }
        argo
    }

    fn applies(&self, app: &str) -> String {
        self.at.lock().unwrap()[app].clone()
    }

    fn pins(&self) -> Vec<(String, String)> {
        self.pins.lock().unwrap().clone()
    }
}

impl GitOpsEngine for Argo {
    async fn applied(
        &self,
        _app: &AppRef,
        _revision: &str,
    ) -> Result<Applied, tenir_cluster::Error> {
        Ok(Applied {
            revision: None,
            synced: false,
            healthy: false,
            message: Some("a stand-in".into()),
        })
    }

    async fn target(&self, app: &AppRef) -> Result<Target, tenir_cluster::Error> {
        let revision = self.applies(&app.name);
        Ok(Target {
            synced: Some(revision.clone()),
            revision,
            keeps_a_pin: true,
        })
    }

    async fn pin(&self, app: &AppRef, revision: &str) -> Result<(), tenir_cluster::Error> {
        self.at
            .lock()
            .unwrap()
            .insert(app.name.clone(), revision.to_owned());
        self.pins
            .lock()
            .unwrap()
            .push((app.name.clone(), revision.to_owned()));
        Ok(())
    }
}

struct Setup {
    _dir: TempDir,
    bare: PathBuf,
    argo: Argo,
    keeper: Keeper<LocalHost, GitDir, Argo, NoChecks>,
    first: String,
}

/// The record `lab` on a host whose check passes everything, and Argo CD
/// pinned to its first commit.
fn setup() -> Setup {
    let dir = TempDir::new().unwrap();
    let files = tree(&fixtures().join("records/trees/lab"));
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        identity("tenir[bot]"),
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let bare = host.repository().to_owned();
    let first = head(&bare);
    let argo = Argo::pinned_to(&first);
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        GitDir(bare.clone()),
        Index::builtin().unwrap(),
    );
    let inputs = keeper.inputs.clone();
    let mut keeper = keeper.with(argo.clone(), NoChecks, inputs);
    keeper.judge = Some(Judge::offline());
    Setup {
        _dir: dir,
        bare,
        argo,
        keeper,
        first,
    }
}

fn head(bare: &Path) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(bare)
        .args(["rev-parse", "refs/heads/main"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Commits `files` straight to main, with no pull request and no check.
fn push(bare: &Path, files: &Files, message: &str) -> String {
    let dir = TempDir::new().unwrap();
    let work = Workdir::clone(
        bare.to_str().unwrap(),
        &dir.path().join("work"),
        identity("mallory"),
    )
    .unwrap();
    work.checkout("main").unwrap();
    work.commit(files, message).unwrap();
    work.push("main").unwrap();
    head(bare)
}

/// Opens a pull request of `files` as `author` and merges it: its check
/// passes, whatever the change.
async fn merge(setup: &Setup, branch: &str, files: Files, author: &str) -> String {
    let change = setup
        .keeper
        .host
        .open_change_as(
            NewChange {
                branch: branch.into(),
                title: branch.into(),
                body: String::new(),
                files,
            },
            author,
        )
        .unwrap();
    setup.keeper.host.merge(&change).await.unwrap();
    head(&setup.bare)
}

/// The decision about `commit` at main's head, by its id.
fn decision_about(bare: &Path, commit: &str) -> Option<String> {
    let (record, _) = Snapshot::from_git(bare, "main").unwrap();
    record
        .decisions
        .iter()
        .find(|(_, d)| d.cause == cause(commit))
        .map(|(id, _)| id.to_string())
}

fn refused(status: &Status) -> Option<(&str, &str)> {
    match status {
        Status::Refused {
            revision, applied, ..
        } => Some((revision, applied)),
        _ => None,
    }
}

#[tokio::test]
async fn a_failing_commit_pushed_to_main_is_not_applied_and_a_decision_opens() {
    let setup = setup();
    // A generated file edited by hand, which the gate refuses whoever brings it.
    let bad = push(
        &setup.bare,
        &case("hand-edited-generated"),
        "Edit the installer's access",
    );

    let status = setup.keeper.tick().await;
    let Status::Opened { change, title } = status else {
        panic!("no decision opened: {status:?}");
    };
    assert!(title.starts_with("A decision for ops"), "{title}");
    assert!(title.contains(&bad[..12]), "{title}");
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());
    assert_eq!(setup.argo.applies("tenir-system"), setup.first);

    // Tenir's decision merges; main still holds the commit, which stays out.
    let status = setup.keeper.tick().await;
    assert!(
        matches!(status, Status::Merged { change: c, .. } if c == change),
        "{status:?}"
    );
    assert!(decision_about(&setup.bare, &bad).is_some());
    let status = setup.keeper.tick().await;
    assert_eq!(
        refused(&status),
        Some((bad.as_str(), setup.first.as_str())),
        "{status:?}"
    );
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());
    assert_eq!(setup.argo.applies("tenir-apps"), setup.first);
}

#[tokio::test]
async fn a_passing_commit_is_applied() {
    let setup = setup();
    // A patch the charter lets Tenir make alone, in Tenir's pull request.
    let good = merge(&setup, "tenir/patch", case("allowed-alone"), "tenir[bot]").await;

    let status = setup.keeper.tick().await;
    assert!(refused(&status).is_none(), "{status:?}");
    assert_eq!(
        setup.argo.pins(),
        [
            ("tenir-system".to_owned(), good.clone()),
            ("tenir-apps".to_owned(), good.clone()),
        ]
    );
}

#[tokio::test]
async fn a_forged_or_missing_check_does_not_let_a_failing_commit_through() {
    let setup = setup();
    // The check passed, forged: an install that needs ops' approval, and has none.
    let forged = merge(&setup, "tenir/ax", case("needs-ops"), "tenir[bot]").await;
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.contains(&forged[..12])),
        "{status:?}"
    );
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());

    // No check at all: Tenir's own patch, pushed straight to main by
    // someone the host cannot name, is nobody's to make alone.
    let setup = self::setup();
    let missing = push(&setup.bare, &case("allowed-alone"), "Raise the timeout");
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.contains(&missing[..12])),
        "{status:?}"
    );
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());
}

#[tokio::test]
async fn the_cluster_stays_on_the_last_commit_that_passed() {
    let setup = setup();
    let good = merge(&setup, "tenir/patch", case("allowed-alone"), "tenir[bot]").await;
    setup.keeper.tick().await;
    assert_eq!(setup.argo.applies("tenir-system"), good);

    let bad = push(
        &setup.bare,
        &case("hand-edited-generated"),
        "Edit the installer's access",
    );
    // The decision opens and merges.
    assert!(matches!(setup.keeper.tick().await, Status::Opened { .. }));
    assert!(matches!(setup.keeper.tick().await, Status::Merged { .. }));
    // A commit after it that would pass alone does not carry it in.
    let notes = BTreeMap::from([("docs/notes.md".to_owned(), Some(b"More notes.\n".to_vec()))]);
    merge(&setup, "tenir/notes", notes, "tenir[bot]").await;
    let status = setup.keeper.tick().await;
    assert_eq!(
        refused(&status),
        Some((bad.as_str(), good.as_str())),
        "{status:?}"
    );
    assert_eq!(setup.argo.applies("tenir-system"), good);
    assert_eq!(setup.argo.applies("tenir-apps"), good);

    // Ops answer: put main back. Tenir opens the revert, it merges, and the
    // cluster moves to it, which holds what the cluster ran.
    let id = decision_about(&setup.bare, &bad).unwrap();
    let path = format!("decisions/{id}.yaml");
    let (record, _) = Snapshot::from_git(&setup.bare, "main").unwrap();
    let mut text = String::from_utf8(record.files[&path].clone()).unwrap();
    text.push_str(&format!(
        "answer: {{ option: revert, by: avery, at: {} }}\n",
        tenir_keeper::now()
    ));
    push(
        &setup.bare,
        &BTreeMap::from([(path, Some(text.into_bytes()))]),
        "Answer: revert",
    );
    let (answered, errors) = Snapshot::from_git(&setup.bare, "main").unwrap();
    assert!(
        answered.decisions[&id.parse().unwrap()].answer.is_some(),
        "{errors:?}"
    );
    let status = setup.keeper.tick().await;
    let Status::Opened { change, title } = status else {
        panic!("no revert opened: {status:?}");
    };
    assert!(title.contains(&good[..12]), "{title}");
    setup
        .keeper
        .host
        .merge(&ChangeRef {
            number: change,
            branch: String::new(),
        })
        .await
        .unwrap();
    let reverted = head(&setup.bare);
    let status = setup.keeper.tick().await;
    assert!(refused(&status).is_none(), "{status:?}");
    assert_eq!(setup.argo.applies("tenir-system"), reverted);
    assert_eq!(setup.argo.applies("tenir-apps"), reverted);
}
