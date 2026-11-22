// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Declarations on the local host: one from a member of the team is picked
//! up once, one from someone outside the team gets a comment with the reason
//! and nothing else, and Tenir's own changes are not declarations.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{ChangeRef, Files, Gate, GitHost, NewChange};
use tenir_keeper::declare::{DRAFTING, PickedUp, REFUSED, pick_up};
use tenir_keeper::{GitDir, Keeper};
use tenir_packs::Index;
use tenir_record::{Name, Snapshot};

fn tree() -> Files {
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/lab");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

fn host(dir: &TempDir) -> LocalHost {
    let identity = Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    };
    LocalHost::create(
        dir.path(),
        &tree(),
        "tenir[bot]",
        identity,
        Box::new(|_| Gate::Pending),
    )
    .unwrap()
}

fn declaration(team: &str, name: &str) -> NewChange {
    let file = format!(
        "kind: Workload\nversion: v1alpha1\ntype: task\nteam: {team}\nimage: ghcr.io/acme/{name}-agent:1.0\n"
    );
    NewChange {
        branch: format!("declare/{team}/{name}"),
        title: format!("Declare {team}/{name}"),
        body: String::new(),
        files: [(
            format!("workloads/{team}/{name}/workload.yaml"),
            Some(file.into_bytes()),
        )]
        .into(),
    }
}

async fn charter(host: &LocalHost) -> tenir_record::charter::Charter {
    let head = host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record.charters[&Name::new("lab").unwrap()].clone()
}

#[tokio::test]
async fn a_member_s_declaration_is_picked_up_once_and_an_outsider_s_is_refused() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let source = GitDir(host.repository().to_owned());
    let alice = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let mallory = host
        .open_change_as(declaration("growth", "other"), "mallory")
        .unwrap();
    let ours = host
        .open_change(declaration("growth", "ours"))
        .await
        .unwrap();
    let charter = charter(&host).await;

    let picked = pick_up(&host, &source, &charter).await.unwrap();
    assert_eq!(picked.len(), 2, "{picked:#?}");
    let PickedUp::Draft(drafted) = &picked[0] else {
        panic!("alice is in growth: {picked:#?}");
    };
    assert_eq!(drafted.change, alice);
    assert_eq!(drafted.workload.to_string(), "growth/notes");
    assert_eq!(drafted.image, "ghcr.io/acme/notes-agent:1.0");
    let PickedUp::Refused { change, reason, .. } = &picked[1] else {
        panic!("mallory is not in growth: {picked:#?}");
    };
    assert_eq!(change, &mallory);
    assert!(
        reason.contains("mallory is not a member of growth"),
        "{reason}"
    );

    let again = pick_up(&host, &source, &charter).await.unwrap();
    assert!(again.is_empty(), "picked up once: {again:#?}");

    let comments = |c: &ChangeRef| {
        let c = c.clone();
        let host = &host;
        async move { host.comments(&c).await.unwrap() }
    };
    let on_alice = comments(&alice).await;
    assert_eq!(on_alice.len(), 1);
    assert!(on_alice[0].body.contains(DRAFTING), "{on_alice:?}");
    let on_mallory = comments(&mallory).await;
    assert_eq!(on_mallory.len(), 1);
    assert!(on_mallory[0].body.contains(REFUSED), "{on_mallory:?}");
    assert_eq!(
        host.change(&mallory).await.unwrap().paths,
        ["workloads/growth/other/workload.yaml"],
        "nothing else is pushed to an outsider's declaration"
    );
    assert!(
        comments(&ours).await.is_empty(),
        "Tenir's own change is no declaration"
    );
}

#[tokio::test]
async fn the_keeper_picks_a_declaration_up_on_its_tick_once() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let alice = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    );

    keeper.tick().await;
    let first = keeper.picked_up();
    assert!(
        matches!(first.as_slice(), [PickedUp::Draft(d)] if d.change == alice),
        "{first:#?}"
    );
    keeper.tick().await;
    assert!(keeper.picked_up().is_empty(), "once");
    assert_eq!(keeper.host.comments(&alice).await.unwrap().len(), 1);
}

/// Records the declarations whose trial moved on.
#[derive(Default)]
struct Tries(std::sync::Mutex<Vec<u64>>);

impl tenir_keeper::trial::Trials for Tries {
    fn wrap<'a>(
        &'a self,
        _key: &'a str,
        _image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = tenir_keeper::trial::Wrap> + Send + 'a>>
    {
        Box::pin(async { tenir_keeper::trial::Wrap::Failed("no wraps here".into()) })
    }
    fn clean_wrap<'a>(
        &'a self,
        _key: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
    fn advance<'a>(
        &'a self,
        declaration: &'a tenir_keeper::declare::Declaration,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = tenir_keeper::trial::Progress> + Send + 'a>,
    > {
        Box::pin(async move {
            self.0.lock().unwrap().push(declaration.change.number);
            tenir_keeper::trial::Progress::Running
        })
    }
    fn clean<'a>(
        &'a self,
        _declaration: &'a tenir_keeper::declare::Declaration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

/// Commits a file straight to the bare repository's main.
fn commit_to_main(bare: &Path, path: &str, text: &str) {
    let work = TempDir::new().unwrap();
    let run = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=ops", "-c", "user.email=ops@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(work.path(), &["clone", "-q", bare.to_str().unwrap(), "w"]);
    let w = work.path().join("w");
    std::fs::write(w.join(path), text).unwrap();
    run(&w, &["commit", "-qam", "ops changes the charter"]);
    run(&w, &["push", "-q", "origin", "HEAD:main"]);
}

/// A drafting mark in a comment that Tenir did not post starts no trial,
/// and the declaration still gets Tenir's answer.
#[tokio::test]
async fn a_mark_that_tenir_did_not_post_starts_nothing() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let mallory = host
        .open_change_as(declaration("growth", "other"), "mallory")
        .unwrap();
    // Mallory writes Tenir's mark herself.
    host.comment_as(&mallory, "mallory", &format!("Go ahead.\n\n{DRAFTING}"))
        .unwrap();
    let source = GitDir(host.repository().to_owned());
    let tries = std::sync::Arc::new(Tries::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_trials(tries.clone());
    keeper.tick().await;
    keeper.tick().await;
    assert!(
        tries.0.lock().unwrap().is_empty(),
        "no trial for mallory's image"
    );
    let comments = keeper.host.comments(&mallory).await.unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.author == "tenir[bot]" && c.body.contains(REFUSED)),
        "{comments:#?}"
    );
}

/// A declarer taken off the team before the draft gets none.
#[tokio::test]
async fn a_draft_checks_the_team_again() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let alice = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let source = GitDir(host.repository().to_owned());
    let tries = std::sync::Arc::new(Tries::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_trials(tries.clone());
    keeper.tick().await;
    assert_eq!(*tries.0.lock().unwrap(), [alice.number]);
    let bare = keeper.host.repository().to_owned();
    let charter = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/lab/charter/lab.yaml"),
    )
    .unwrap();
    assert!(charter.contains("growth: [alice, bob]"));
    commit_to_main(
        &bare,
        "charter/lab.yaml",
        &charter.replace("growth: [alice, bob]", "growth: [bob]"),
    );
    keeper.tick().await;
    keeper.tick().await;
    assert_eq!(
        *tries.0.lock().unwrap(),
        [alice.number],
        "no step once alice is off the team"
    );
    let comments = keeper.host.comments(&alice).await.unwrap();
    assert!(
        comments.iter().any(|c| c.author == "tenir[bot]"
            && c.body.contains(REFUSED)
            && c.body.contains("alice is not a member of growth")),
        "{comments:#?}"
    );
}
