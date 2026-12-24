// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper asks GitHub, counted as the GitHub client asks it, and an
//! hour of ticks, one every 30 s, against the 5,000 requests an hour that
//! GitHub gives the `tenir` app's installation.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{
    ChangeRef, ChangeStatus, Comment, Error, Files, Gate, GitHost, NewChange, Revision,
};
use tenir_keeper::execute::Checker;
use tenir_keeper::plan::Inputs;
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult};
use tenir_record::platform::Component;
use tenir_record::{Name, RecordPath, Snapshot};

/// GitHub's limit for an app's installation, an hour.
const LIMIT: u64 = 5_000;
/// The keeper's ticks in an hour, one every 30 s.
const TICKS: u64 = 120;

/// A host that counts the requests GitHub's client makes for each call
/// (`crates/tenir-githost/src/github.rs`). A pull request's state is four:
/// the pull request, its head's check runs of the gate, its reviews and its
/// files. A list of the open pull requests is one, then a state for each.
/// Git's fetches and pushes are no REST requests, and count nothing.
struct Counted {
    host: LocalHost,
    requests: AtomicU64,
    /// The requests, by the call that made them.
    by_call: Mutex<BTreeMap<&'static str, u64>>,
}

impl Counted {
    fn add(&self, call: &'static str, n: u64) {
        self.requests.fetch_add(n, Ordering::SeqCst);
        *self.by_call.lock().unwrap().entry(call).or_default() += n;
    }

    fn requests(&self) -> u64 {
        self.requests.load(Ordering::SeqCst)
    }

    fn by_call(&self) -> BTreeMap<&'static str, u64> {
        self.by_call.lock().unwrap().clone()
    }

    async fn listed(&self) -> Result<u64, Error> {
        let open = self.host.all_open_changes().await?;
        Ok(1 + 4 * open.len() as u64)
    }
}

impl GitHost for Counted {
    async fn head(&self) -> Result<Revision, Error> {
        self.add("head", 1);
        self.host.head().await
    }
    async fn open_change(&self, change: NewChange) -> Result<ChangeRef, Error> {
        self.add("open_change", 1);
        self.host.open_change(change).await
    }
    async fn push_to_change(&self, change: &ChangeRef, files: Files) -> Result<(), Error> {
        self.host.push_to_change(change, files).await
    }
    async fn rebuild_change(
        &self,
        on: &ChangeRef,
        head: &Revision,
        change: NewChange,
    ) -> Result<(), Error> {
        self.add("rebuild_change", 1);
        self.host.rebuild_change(on, head, change).await
    }
    async fn behind(&self, head: &Revision) -> Result<bool, Error> {
        self.add("behind", 1);
        self.host.behind(head).await
    }
    async fn made_on_main(&self, change: &ChangeStatus) -> Result<Option<bool>, Error> {
        self.add("made_on_main", 1);
        self.host.made_on_main(change).await
    }
    async fn change(&self, change: &ChangeRef) -> Result<ChangeStatus, Error> {
        self.add("change", 4);
        self.host.change(change).await
    }
    async fn find_change(&self, branch: &str) -> Result<Option<ChangeStatus>, Error> {
        let found = self.host.find_change(branch).await?;
        self.add("find_change", if found.is_some() { 5 } else { 1 });
        Ok(found)
    }
    async fn has_branch(&self, branch: &str) -> Result<bool, Error> {
        self.host.has_branch(branch).await
    }
    async fn delete_branch(&self, branch: &str) -> Result<(), Error> {
        self.host.delete_branch(branch).await
    }
    async fn open_changes(&self, under: &RecordPath) -> Result<Vec<ChangeStatus>, Error> {
        self.add("open_changes", self.listed().await?);
        self.host.open_changes(under).await
    }
    async fn all_open_changes(&self) -> Result<Vec<ChangeStatus>, Error> {
        self.add("all_open_changes", self.listed().await?);
        self.host.all_open_changes().await
    }
    async fn comments(&self, change: &ChangeRef) -> Result<Vec<Comment>, Error> {
        self.add("comments", 1);
        self.host.comments(change).await
    }
    async fn merge(&self, change: &ChangeRef) -> Result<Revision, Error> {
        self.add("merge", 5);
        self.host.merge(change).await
    }
    async fn run_gate(&self, change: &ChangeRef) -> Result<(), Error> {
        self.add("run_gate", 1);
        self.host.run_gate(change).await
    }
    async fn close_change(&self, change: &ChangeRef) -> Result<(), Error> {
        self.add("close_change", 1);
        self.host.close_change(change).await
    }
    async fn comment(&self, change: &ChangeRef, body: &str) -> Result<(), Error> {
        self.add("comment", 1);
        self.host.comment(change, body).await
    }
}

/// Argo CD has applied nothing of the build: it is not merged.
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

/// Every check passes.
struct Passes;

impl Checker for Passes {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        vec![CheckRecord {
            name: format!("{}-ready", step.id),
            result: CheckResult::Passed,
            at: now(),
            evidence: "ready".into(),
        }]
    }
}

/// Trials and wraps that never end: the keeper in the cluster has trials,
/// so it looks for drafts at every tick.
struct Running;

impl tenir_keeper::trial::Trials for Running {
    fn wrap<'a>(
        &'a self,
        _key: &'a str,
        _image: &'a str,
        _record: &'a Snapshot,
        _cluster: &'a Name,
    ) -> Pin<Box<dyn Future<Output = tenir_keeper::trial::Wrap> + Send + 'a>> {
        Box::pin(async { tenir_keeper::trial::Wrap::Running })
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

/// The planner's inputs on a cluster where `tenir install` applied Argo CD
/// and the keeper.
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

/// A record whose cluster holds nothing yet, with Tenir's first build open
/// and waiting on its gate.
async fn waiting(dir: &TempDir) -> (Keeper<Counted, GitDir, AppliesNothing, Passes>, PathBuf) {
    // rustls 0.23.48 deprecates ring for its lack of post-quantum key exchange; Tenir keeps ring.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/empty");
    let host = LocalHost::create(
        dir.path(),
        &read_tree(&root),
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let source = GitDir(host.repository().to_owned());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        Counted {
            host,
            requests: AtomicU64::new(0),
            by_call: Mutex::new(BTreeMap::new()),
        },
        source,
        Index::builtin().unwrap(),
    )
    .with(AppliesNothing, Passes, inputs())
    .with_trials(std::sync::Arc::new(Running));
    let opened = keeper.tick().await;
    assert!(matches!(opened, Status::Opened { .. }), "{opened:?}");
    // The first tick that sees the change asks where it was made, once: the
    // answer stands until main or the change moves.
    let asked = async || keeper.host.by_call().get("made_on_main").copied();
    assert_eq!(asked().await, None);
    for _ in 0..3 {
        keeper.tick().await;
        assert_eq!(asked().await, Some(1));
    }
    (keeper, root)
}

/// A person's pull request: every other one on a workload, the others on
/// the README.
fn persons(root: &Path, n: usize) -> (NewChange, &'static str) {
    let who = ["alice", "bob"][n % 2];
    let (path, text) = if n.is_multiple_of(2) {
        let path = "workloads/growth/triage/workload.yaml";
        let text = std::fs::read_to_string(root.join(path)).unwrap() + &format!("# note {n}\n");
        (path, text)
    } else {
        ("README.md", format!("record, edit {n}\n"))
    };
    let change = NewChange {
        branch: format!("{who}/edit-{n}"),
        title: format!("Edit {n}"),
        body: String::new(),
        files: BTreeMap::from([(path.to_owned(), Some(text.into_bytes()))]),
    };
    (change, who)
}

/// What one tick asks GitHub while Tenir's change waits: two ticks in a
/// row, which ask the same.
async fn one_tick(
    keeper: &Keeper<Counted, GitDir, AppliesNothing, Passes>,
) -> (u64, BTreeMap<&'static str, u64>) {
    let mut asked = Vec::new();
    let mut calls = BTreeMap::new();
    for _ in 0..2 {
        let before = keeper.host.requests();
        calls = keeper.host.by_call();
        let status = keeper.tick().await;
        assert!(matches!(status, Status::Waiting { .. }), "{status:?}");
        asked.push(keeper.host.requests() - before);
    }
    assert_eq!(asked[0], asked[1], "each tick asks as much");
    let last = keeper
        .host
        .by_call()
        .into_iter()
        .map(|(call, n)| (call, n - calls.get(call).copied().unwrap_or(0)))
        .filter(|(_, n)| *n > 0)
        .collect();
    (asked[1], last)
}

/// Up to which number of open pull requests an hour stays under the limit:
/// Tenir's and five people's.
const UNDER: usize = 6;
/// How many the test opens, to show where the limit is passed.
const MOST: usize = 8;

/// An hour of ticks, one every 30 s, against the number of open pull
/// requests: Tenir's first build, waiting on its gate, and people's pull
/// requests beside it, every other one on a workload. A tick lists the open
/// pull requests once, so each one costs it its state, four requests. A
/// person's costs its comments too: once for the drafts, and on a workload
/// twice more, for what the console shows and for the declarations. An
/// hour stays under GitHub's limit with six open.
#[tokio::test]
async fn an_hour_of_ticks_against_the_open_pull_requests() {
    let dir = TempDir::new().unwrap();
    let (keeper, root) = waiting(&dir).await;
    let mut rows = Vec::new();
    for open in 1..=MOST {
        if open > 1 {
            let (change, who) = persons(&root, open - 2);
            keeper.host.host.open_change_as(change, who).unwrap();
        }
        let (tick, calls) = one_tick(&keeper).await;
        println!(
            "{open} open: a tick asks GitHub {tick} requests, an hour {}: {calls:?}",
            tick * TICKS
        );
        rows.push((open, tick));
    }
    for pair in rows.windows(2) {
        let ((_, fewer), (open, more)) = (pair[0], pair[1]);
        assert!(
            more - fewer <= 4 + 3,
            "pull request {open} costs a tick {} requests: its state and its comments are 7 at most",
            more - fewer
        );
    }
    for (open, tick) in rows.into_iter().take(UNDER) {
        assert!(
            tick * TICKS < LIMIT,
            "with {open} open, an hour of ticks asks GitHub {} requests, past {LIMIT}",
            tick * TICKS
        );
    }
}
