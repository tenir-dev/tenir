// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Main moves while a change of Tenir's waits for ops: ops hold the
//! platform, approve the change while it is held, and release the hold.
//! The gate judges a change against main as it is, so the keeper builds
//! its change again on main's head. What ops approved before is not what
//! is open now, so the change waits for them again, and merges once they
//! approve it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{ChangeRef, Files, Gate, GitHost};
use tenir_keeper::{GitDir, Keeper, Status};
use tenir_packs::Index;
use tenir_record::Name;

const CHARTER: &str = "charter/lab.yaml";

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

/// The gate as `tenir verify` runs it: it passes when every change is
/// allowed, waits while changes need approvals, and fails otherwise.
fn gate() -> Box<GateFn> {
    Box::new(|input| {
        let packs = Index::builtin().unwrap();
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: tenir_keeper::now(),
        };
        let judged = tenir_packs::gate::judge(
            input.repository,
            &input.base.0,
            &input.head.0,
            asked,
            &packs,
            &|_, _| Vec::new(),
        );
        match judged.as_ref().map(tenir_packs::gate::said) {
            Ok(tenir_packs::gate::Said::Passed) => Gate::Passed,
            Ok(tenir_packs::gate::Said::Waiting) => Gate::Pending,
            Ok(tenir_packs::gate::Said::Failed(summary)) => Gate::Failed { summary },
            Err(summary) => Gate::Failed {
                summary: summary.clone(),
            },
        }
    })
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.test"),
    }
}

/// Commits the charter straight to main, as ops do by hand.
fn commit_charter(bare: &Path, charter: &str, message: &str) {
    let dir = TempDir::new().unwrap();
    let work = Workdir::clone(
        bare.to_str().unwrap(),
        &dir.path().join("work"),
        identity("avery"),
    )
    .unwrap();
    work.checkout("main").unwrap();
    let files = BTreeMap::from([(CHARTER.to_owned(), Some(charter.as_bytes().to_vec()))]);
    work.commit(&files, message).unwrap();
    work.push("main").unwrap();
}

#[tokio::test]
async fn a_change_main_moved_past_is_built_again_on_main_and_waits_for_ops_again() {
    let dir = TempDir::new().unwrap();
    let files = tree("lab");
    let charter = String::from_utf8(files[CHARTER].clone().unwrap()).unwrap();
    let held = charter.replacen("cluster: lab\n", "cluster: lab\nstate: held\n", 1);
    assert_ne!(held, charter);
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        identity("tenir[bot]"),
        gate(),
    )
    .unwrap();
    let bare = host.repository().to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        GitDir(bare.clone()),
        Index::builtin().unwrap(),
    );

    let Status::Opened { change, title } = keeper.tick().await else {
        panic!("the keeper opened nothing");
    };
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    assert_eq!(
        keeper.host.change(&reference).await.unwrap().gate,
        Gate::Pending
    );

    commit_charter(&bare, &held, "Ops hold the platform");
    assert!(matches!(keeper.tick().await, Status::Held { .. }));
    keeper.host.approve(&reference, "avery").unwrap();
    commit_charter(&bare, &charter, "Ops release the hold");

    let before = keeper.host.change(&reference).await.unwrap().head;
    let status = keeper.tick().await;
    assert_eq!(
        status,
        Status::Rebuilt {
            change,
            title: title.clone()
        },
        "the change fails the gate once main moved"
    );
    let rebuilt = keeper.host.change(&reference).await.unwrap();
    assert_ne!(rebuilt.head, before);
    assert!(!keeper.host.behind(&rebuilt.head).await.unwrap());
    assert!(rebuilt.approvals.is_empty(), "{:?}", rebuilt.approvals);
    assert_eq!(rebuilt.gate, Gate::Pending, "{:?}", rebuilt.gate);
    assert_eq!(
        keeper.tick().await,
        Status::Waiting {
            change,
            title,
            gate: Gate::Pending
        }
    );

    keeper.host.approve(&reference, "avery").unwrap();
    assert!(
        matches!(keeper.tick().await, Status::Merged { change: merged, .. } if merged == change)
    );
}

#[tokio::test]
async fn a_change_main_has_not_moved_past_stays_as_it_is() {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        &tree("lab"),
        "tenir[bot]",
        identity("tenir[bot]"),
        gate(),
    )
    .unwrap();
    let bare = host.repository().to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        GitDir(bare),
        Index::builtin().unwrap(),
    );
    let Status::Opened { change, .. } = keeper.tick().await else {
        panic!("the keeper opened nothing");
    };
    let reference = ChangeRef {
        number: change,
        branch: String::new(),
    };
    keeper.host.approve(&reference, "avery").unwrap();
    let head = keeper.host.change(&reference).await.unwrap().head;
    assert!(!keeper.host.behind(&head).await.unwrap());
    assert!(
        matches!(keeper.tick().await, Status::Merged { change: merged, .. } if merged == change)
    );
}
