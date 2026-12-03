// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The one guard for a change's branch: what the host holds on it, and an
//! opening that removes what a stop left and never touches what is under
//! way or what a person closed.

use std::collections::BTreeMap;
use std::path::Path;

use tempfile::TempDir;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost, NewChange};
use tenir_keeper::branch::{Branch, branch, open};

fn host(dir: &TempDir) -> LocalHost {
    let files: Files = BTreeMap::from([("README.md".to_owned(), Some(b"record\n".to_vec()))]);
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

fn change(branch: &str) -> NewChange {
    NewChange {
        branch: branch.into(),
        title: format!("Change on {branch}"),
        body: String::new(),
        files: [(format!("{branch}.txt"), Some(b"x\n".to_vec()))].into(),
    }
}

/// Pushes `branch` with one commit and no pull request.
fn push_alone(bare: &Path, branch: &str) {
    let work = TempDir::new().unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(work.path(), &["clone", "-q", bare.to_str().unwrap(), "w"]);
    let w = work.path().join("w");
    std::fs::write(w.join("cut-short.txt"), "x\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-qm", "cut short"]);
    git(
        &w,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
    );
}

#[tokio::test]
async fn the_guard_tells_the_five_states_apart() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    assert_eq!(branch(&host, "tenir/free").await.unwrap(), Branch::Free);

    push_alone(host.repository(), "tenir/orphan");
    assert_eq!(branch(&host, "tenir/orphan").await.unwrap(), Branch::Orphan);

    let opened = host.open_change(change("tenir/open")).await.unwrap();
    assert!(matches!(
        branch(&host, "tenir/open").await.unwrap(),
        Branch::Open(found) if found.change == opened
    ));

    let merged = host.open_change(change("tenir/merged")).await.unwrap();
    host.merge(&merged).await.unwrap();
    assert!(matches!(
        branch(&host, "tenir/merged").await.unwrap(),
        Branch::Merged(found) if found.change == merged
    ));

    let closed = host.open_change(change("tenir/closed")).await.unwrap();
    host.close(&closed).unwrap();
    assert!(matches!(
        branch(&host, "tenir/closed").await.unwrap(),
        Branch::Closed(found) if found.change == closed
    ));
}

#[tokio::test]
async fn an_opening_takes_what_a_stop_left_and_nothing_under_way_or_closed() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    // A stop between the push and the pull request: the branch is removed
    // and the change opens from main with its own files.
    push_alone(host.repository(), "tenir/orphan");
    let opened = open(&host, change("tenir/orphan")).await.unwrap();
    let status = host.change(&opened).await.unwrap();
    assert_eq!(status.paths, ["tenir/orphan.txt"]);

    // A new round on a branch whose pull request merged.
    let merged = host.open_change(change("tenir/again")).await.unwrap();
    host.merge(&merged).await.unwrap();
    let again = open(&host, change("tenir/again")).await.unwrap();
    assert_ne!(again.number, merged.number);

    // What is under way, or what a person closed, is not touched.
    let under_way = host.open_change(change("tenir/open")).await.unwrap();
    assert!(open(&host, change("tenir/open")).await.is_err());
    let closed = host.open_change(change("tenir/closed")).await.unwrap();
    host.close(&closed).unwrap();
    assert!(open(&host, change("tenir/closed")).await.is_err());
    assert_eq!(
        branch(&host, "tenir/open").await.unwrap(),
        Branch::Open(host.change(&under_way).await.unwrap())
    );
}

/// Merges a change of `branch`, so that main moves on.
async fn moved_on(host: &LocalHost, branch: &str) {
    let opened = host.open_change(change(branch)).await.unwrap();
    host.merge(&opened).await.unwrap();
}

/// What a person closed stays closed while main holds the commit it was
/// made on, and frees its branch once main was moved back past it.
#[tokio::test]
async fn a_person_s_close_counts_for_the_history_it_was_made_in() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let first = host.head().await.unwrap();
    moved_on(&host, "tenir/one").await;
    let base = host.head().await.unwrap();
    let closed = host.open_change(change("tenir/closed")).await.unwrap();
    host.close(&closed).unwrap();
    let stands = async || {
        matches!(
            branch(&host, "tenir/closed").await.unwrap(),
            Branch::Closed(found) if found.change == closed
        )
    };
    assert!(stands().await, "in the history it was made in");
    moved_on(&host, "tenir/two").await;
    assert!(stands().await, "main moved on");
    host.move_main(&base).unwrap();
    assert!(stands().await, "main was moved back to its very base");

    host.move_main(&first).unwrap();
    assert_eq!(branch(&host, "tenir/closed").await.unwrap(), Branch::Orphan);
    let again = open(&host, change("tenir/closed")).await.unwrap();
    assert_ne!(again.number, closed.number);
    // That one, closed in this history, counts in it.
    host.close(&again).unwrap();
    assert!(matches!(
        branch(&host, "tenir/closed").await.unwrap(),
        Branch::Closed(found) if found.change == again
    ));
}

/// A host that cannot say where a closed change was made says nothing
/// against the person's close.
#[tokio::test]
async fn a_close_of_an_unknown_history_stands() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let first = host.head().await.unwrap();
    moved_on(&host, "tenir/one").await;
    let closed = host.open_change(change("tenir/closed")).await.unwrap();
    host.close(&closed).unwrap();
    host.move_main(&first).unwrap();
    let file = dir.path().join(format!("pulls/{}.json", closed.number));
    let mut pull: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    pull.as_object_mut().unwrap().remove("base").unwrap();
    std::fs::write(&file, pull.to_string()).unwrap();
    assert!(matches!(
        branch(&host, "tenir/closed").await.unwrap(),
        Branch::Closed(_)
    ));
}
