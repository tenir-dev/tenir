// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir's own open pull requests that the record no longer leads to: the
//! keeper says why on each and closes it. One that may still mean
//! something, one by anyone else and one a person answered stay open. And
//! the way back from a person's close: reopening the pull request.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tempfile::TempDir;
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{
    ChangeRef, ChangeStatus, Comment, Error, Files, Gate, GitHost, NewChange, Revision, State,
};
use tenir_keeper::{GitDir, Keeper, RecordSource, Status};
use tenir_packs::Index;
use tenir_record::changelog::{ChangelogEntry, ChangelogKind, Outcome, Rule};
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, RecordPath, Snapshot};

const NOSY: &str = "workloads/growth/nosy/workload.yaml";
const TRIAGE: &str = "workloads/growth/triage/workload.yaml";
const TAKE_OFF: &str = "Take growth/nosy off lab";

/// The built platform, with one accepted workload, `growth/nosy`, to place.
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    let accepted = files[TRIAGE].clone();
    files.retain(|path, _| !path.starts_with("workloads/"));
    files.insert(NOSY.into(), accepted);
    files
}

/// The same with a second accepted workload, `growth/triage`, so that a
/// task is still accepted, and AX still wanted, once nosy leaves.
fn two() -> Files {
    let mut files = tree();
    files.insert(TRIAGE.into(), files[NOSY].clone());
    files
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.test"),
    }
}

/// What the host says of where a change was made, in place of the truth.
#[derive(Clone, Copy)]
enum Says {
    Truth,
    Nothing,
    Error,
}

struct Host {
    local: LocalHost,
    says: Says,
    /// Merges the change whose comments are read, as a person does in the
    /// moment between the keeper's read and its close.
    merges_on_comments: AtomicBool,
    /// How often the keeper read all open changes.
    open_reads: AtomicUsize,
}

impl GitHost for Host {
    async fn head(&self) -> Result<Revision, Error> {
        self.local.head().await
    }
    async fn open_change(&self, change: NewChange) -> Result<ChangeRef, Error> {
        self.local.open_change(change).await
    }
    async fn push_to_change(&self, change: &ChangeRef, files: Files) -> Result<(), Error> {
        self.local.push_to_change(change, files).await
    }
    async fn rebuild_change(
        &self,
        on: &ChangeRef,
        head: &Revision,
        change: NewChange,
    ) -> Result<(), Error> {
        self.local.rebuild_change(on, head, change).await
    }
    async fn behind(&self, head: &Revision) -> Result<bool, Error> {
        self.local.behind(head).await
    }
    async fn made_on_main(&self, change: &ChangeStatus) -> Result<Option<bool>, Error> {
        match self.says {
            Says::Truth => self.local.made_on_main(change).await,
            Says::Nothing => Ok(None),
            Says::Error => Err(Error::Host("GitHub answered 502".into())),
        }
    }
    async fn change(&self, change: &ChangeRef) -> Result<ChangeStatus, Error> {
        self.local.change(change).await
    }
    async fn find_change(&self, branch: &str) -> Result<Option<ChangeStatus>, Error> {
        self.local.find_change(branch).await
    }
    async fn has_branch(&self, branch: &str) -> Result<bool, Error> {
        self.local.has_branch(branch).await
    }
    async fn delete_branch(&self, branch: &str) -> Result<(), Error> {
        self.local.delete_branch(branch).await
    }
    async fn open_changes(&self, under: &RecordPath) -> Result<Vec<ChangeStatus>, Error> {
        self.local.open_changes(under).await
    }
    async fn all_open_changes(&self) -> Result<Vec<ChangeStatus>, Error> {
        self.open_reads.fetch_add(1, Ordering::SeqCst);
        self.local.all_open_changes().await
    }
    async fn comments(&self, change: &ChangeRef) -> Result<Vec<Comment>, Error> {
        let read = self.local.comments(change).await;
        if self.merges_on_comments.swap(false, Ordering::SeqCst) {
            self.local.merge(change).await?;
        }
        read
    }
    async fn merge(&self, change: &ChangeRef) -> Result<Revision, Error> {
        self.local.merge(change).await
    }
    async fn run_gate(&self, change: &ChangeRef) -> Result<(), Error> {
        self.local.run_gate(change).await
    }
    async fn close_change(&self, change: &ChangeRef) -> Result<(), Error> {
        self.local.close_change(change).await
    }
    async fn comment(&self, change: &ChangeRef, body: &str) -> Result<(), Error> {
        self.local.comment(change, body).await
    }
}

/// The record in a Git repository, read as the keeper reads it, whose
/// history the keeper cannot read when `history` is false.
struct Source {
    git: GitDir,
    history: bool,
}

impl RecordSource for Source {
    async fn record(
        &self,
        revision: &Revision,
    ) -> Result<(Snapshot, Vec<tenir_record::RecordError>), tenir_keeper::Error> {
        self.git.record(revision).await
    }
    async fn repository(&self) -> Result<PathBuf, tenir_keeper::Error> {
        if self.history {
            self.git.repository().await
        } else {
            Err(tenir_keeper::Error::Record("no clone".into()))
        }
    }
}

/// Wraps every image at once, as the cluster's wrap Job does.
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
                wrapped: format!(
                    "ghcr.io/acme/agents/nosy:wrap-2-2@sha256:{}",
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

struct Setup {
    _dir: TempDir,
    bare: PathBuf,
    keeper: Keeper<Host, Source>,
    /// Whether the gate passes; it is pending otherwise.
    passes: Arc<AtomicBool>,
}

fn setup() -> Setup {
    setup_on(&tree())
}

fn setup_on(files: &Files) -> Setup {
    let dir = TempDir::new().unwrap();
    let passes = Arc::new(AtomicBool::new(false));
    let gate: Box<GateFn> = {
        let passes = passes.clone();
        Box::new(move |_| {
            if passes.load(Ordering::SeqCst) {
                Gate::Passed
            } else {
                Gate::Pending
            }
        })
    };
    let local = LocalHost::create(
        dir.path(),
        files,
        "tenir[bot]",
        identity("tenir[bot]"),
        gate,
    )
    .unwrap();
    let bare = local.repository().to_owned();
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        Host {
            local,
            says: Says::Truth,
            merges_on_comments: AtomicBool::new(false),
            open_reads: AtomicUsize::new(0),
        },
        Source {
            git: GitDir(bare.clone()),
            history: true,
        },
        Index::builtin().unwrap(),
    )
    .with_trials(Arc::new(Wraps));
    Setup {
        _dir: dir,
        bare,
        keeper,
        passes,
    }
}

impl Setup {
    /// Commits `files` straight to main, as ops do by hand.
    fn commit(&self, files: &Files, message: &str) {
        let dir = TempDir::new().unwrap();
        let work = Workdir::clone(
            self.bare.to_str().unwrap(),
            &dir.path().join("work"),
            identity("avery"),
        )
        .unwrap();
        work.checkout("main").unwrap();
        work.commit(files, message).unwrap();
        work.push("main").unwrap();
    }

    fn notes(&self) {
        let notes = BTreeMap::from([("docs/notes.md".to_owned(), Some(b"Notes.\n".to_vec()))]);
        self.commit(&notes, "Notes");
    }

    async fn head(&self) -> Revision {
        self.keeper.host.head().await.unwrap()
    }

    /// The keeper opens the placement of growth/nosy.
    async fn placed(&self) -> ChangeRef {
        let opened = self.keeper.tick().await;
        let Status::Opened { change, title } = &opened else {
            panic!("{opened:?}");
        };
        assert_eq!(title, "Place growth/nosy on lab");
        ChangeRef {
            number: *change,
            branch: String::new(),
        }
    }

    fn open(&self, branch: &str, files: Files, author: &str) -> ChangeRef {
        self.keeper
            .host
            .local
            .open_change_as(
                NewChange {
                    branch: branch.into(),
                    title: branch.into(),
                    body: String::new(),
                    files,
                },
                author,
            )
            .unwrap()
    }

    async fn state(&self, change: &ChangeRef) -> State {
        self.keeper.host.change(change).await.unwrap().state
    }

    /// What Tenir said as it withdrew `change`; nothing while it is open.
    async fn withdrawn(&self, change: &ChangeRef) -> Option<String> {
        let said: Vec<String> = self
            .keeper
            .host
            .comments(change)
            .await
            .unwrap()
            .into_iter()
            .filter(|c| c.author == "tenir[bot]")
            .map(|c| c.body)
            .filter(|b| b.starts_with(tenir_keeper::branch::CLOSED_BY_TENIR))
            .collect();
        let closed = self.state(change).await == State::Closed;
        assert_eq!(closed, !said.is_empty(), "closed and said go together");
        assert!(said.len() < 2, "said once: {said:#?}");
        said.into_iter().next()
    }

    /// The workloads that main places on lab.
    fn placed_on_main(&self) -> Vec<String> {
        let (record, _) = Snapshot::from_git(&self.bare, "main").unwrap();
        record
            .platforms
            .get(&Name::new("lab").unwrap())
            .map(|p| p.workloads.iter().map(|w| w.workload.to_string()).collect())
            .unwrap_or_default()
    }

    /// Ticks until the keeper opens the change titled `title`, a few ticks
    /// at most.
    async fn opens(&self, title: &str) -> ChangeRef {
        let mut status = self.keeper.tick().await;
        for _ in 0..4 {
            if matches!(&status, Status::Opened { title: t, .. } if t == title) {
                break;
            }
            status = self.keeper.tick().await;
        }
        let Status::Opened { change, title: t } = &status else {
            panic!("{status:?}");
        };
        assert_eq!(t, title);
        ChangeRef {
            number: *change,
            branch: "tenir/unplace/growth/nosy".into(),
        }
    }

    /// On a setup of [`two`]: the keeper places both workloads, the record
    /// retires nosy, and the keeper opens the change that takes nosy off,
    /// which waits for its gate.
    async fn taking_off(&self) -> ChangeRef {
        let both = ["growth/nosy", "growth/triage"];
        self.passes.store(true, Ordering::SeqCst);
        for _ in 0..8 {
            if self.placed_on_main() == both {
                break;
            }
            self.keeper.tick().await;
        }
        assert_eq!(self.placed_on_main(), both);
        self.passes.store(false, Ordering::SeqCst);
        self.commit(&BTreeMap::from([(NOSY.to_owned(), None)]), "Retire nosy");
        let change = self.opens(TAKE_OFF).await;
        let waiting = self.keeper.tick().await;
        assert!(
            matches!(waiting, Status::Waiting { change: c, .. } if c == change.number),
            "{waiting:?}"
        );
        assert_eq!(self.withdrawn(&change).await, None, "it is held");
        change
    }

    /// A few ticks, none of which opens a change to take nosy off.
    async fn takes_nothing_off(&self) {
        for _ in 0..3 {
            let status = self.keeper.tick().await;
            assert!(
                !matches!(&status, Status::Opened { title, .. } if title == TAKE_OFF)
                    && !matches!(status, Status::Failed { .. }),
                "{status:?}"
            );
        }
    }
}

/// A changelog entry about `workload`, as a repair's or a proof's.
fn entry(workload: &str) -> Vec<u8> {
    let entry = ChangelogEntry {
        kind: ChangelogKind::ChangelogEntry,
        version: tenir_record::Version::V1alpha1,
        summary: format!("Run {workload} again"),
        reason: "its run failed".into(),
        class: tenir_record::ChangeClass::WorkloadSameVersion,
        undo: tenir_record::UndoKind::Revert,
        rule: Rule {
            field: "authority.workload-same-version".into(),
            authority: tenir_record::charter::Authority::Alone,
        },
        workloads: vec![WorkloadRef::parse(workload).unwrap()],
        opened_at: tenir_keeper::now(),
        steps: Vec::new(),
        approvals: Vec::new(),
        outcome: Some(Outcome::Done),
    };
    serde_saphyr::to_string(&entry).unwrap().into_bytes()
}

/// A decision about `workload`, answered or not.
fn decision(workload: &str, answered: bool) -> Vec<u8> {
    let mut decision = tenir_keeper::accepted::decision(
        &Name::new("lab").unwrap(),
        &"a".repeat(40),
        &"b".repeat(40),
        "why",
        tenir_keeper::now(),
    );
    let w = WorkloadRef::parse(workload).unwrap();
    decision.cause = format!("run/{workload}/failing");
    decision.owner = tenir_record::Crew::Team(w.team.clone());
    decision.about = Some(w);
    let mut text = serde_saphyr::to_string(&decision).unwrap();
    if answered {
        text.push_str(&format!(
            "answer: {{ option: keep, by: bob, at: {} }}\n",
            tenir_keeper::now()
        ));
    }
    text.into_bytes()
}

/// The placement of a workload that leaves the record is withdrawn, with
/// why, and the keeper goes on.
#[tokio::test]
async fn the_placement_of_a_workload_the_record_no_longer_holds_is_withdrawn() {
    let setup = setup();
    let placement = setup.placed().await;
    let waiting = setup.keeper.tick().await;
    assert!(
        matches!(waiting, Status::Waiting { change, .. } if change == placement.number),
        "{waiting:?}"
    );
    assert_eq!(setup.withdrawn(&placement).await, None, "it is held");

    setup.commit(&BTreeMap::from([(NOSY.to_owned(), None)]), "Retire it");
    let next = setup.keeper.tick().await;
    let said = setup.withdrawn(&placement).await.expect("withdrawn");
    assert!(
        said.contains("about growth/nosy, which the record no longer holds"),
        "{said}"
    );
    assert!(
        !matches!(next, Status::Waiting { change, .. } if change == placement.number)
            && !matches!(next, Status::Failed { .. }),
        "{next:?}"
    );

    // It is nobody's no: accepted again, it is placed again.
    setup.commit(
        &BTreeMap::from([(NOSY.to_owned(), tree()[NOSY].clone())]),
        "Accept it",
    );
    let mut again = setup.keeper.tick().await;
    for _ in 0..3 {
        if matches!(&again, Status::Opened { title, .. } if title == "Place growth/nosy on lab") {
            break;
        }
        again = setup.keeper.tick().await;
    }
    assert!(
        matches!(&again, Status::Opened { change, title } if title == "Place growth/nosy on lab" && *change != placement.number),
        "{again:?}"
    );
}

/// A change that merges between the keeper's read and its close gets no
/// comment that Tenir closes it, and the keeper does not try to close it.
/// It also leaves the tick's list of open changes: the keeper reads that
/// list again where it needs it later in the tick, as after a close.
#[tokio::test]
async fn a_change_that_merges_before_the_keeper_closes_it_gets_no_comment() {
    let setup = setup();
    let placement = setup.placed().await;
    setup.passes.store(true, Ordering::SeqCst);
    setup.commit(&BTreeMap::from([(NOSY.to_owned(), None)]), "Retire it");
    setup
        .keeper
        .host
        .merges_on_comments
        .store(true, Ordering::SeqCst);
    let reads = setup.keeper.host.open_reads.load(Ordering::SeqCst);
    setup.keeper.tick().await;
    assert!(
        setup.keeper.host.open_reads.load(Ordering::SeqCst) >= reads + 2,
        "the open changes are read again after the early return"
    );
    assert_eq!(setup.state(&placement).await, State::Merged);
    assert_eq!(setup.withdrawn(&placement).await, None);
    let comments = setup.keeper.host.comments(&placement).await.unwrap();
    assert!(
        comments.iter().all(|c| !c.body.contains("closes this")),
        "{comments:#?}"
    );
}

/// Proofs, repairs and decisions of workloads the record no longer holds
/// are withdrawn; those of one it holds, and a person's, stay.
#[tokio::test]
async fn what_is_about_a_workload_that_left_is_withdrawn_and_nothing_else() {
    let setup = setup();
    let twelve = "d".repeat(12);
    let log = |id: &str| format!("changelog/lab/{id}.yaml");
    let files = |path: String, bytes: Vec<u8>| -> Files { BTreeMap::from([(path, Some(bytes))]) };
    let bot = "tenir[bot]";
    let gone = [
        setup.open(
            &format!("tenir/prove/growth/gone-{twelve}"),
            files(log("prove-growth-gone"), entry("growth/gone")),
            bot,
        ),
        setup.open(
            "tenir/repair/repair-growth-gone-1",
            files(log("repair-growth-gone-1"), entry("growth/gone")),
            bot,
        ),
        setup.open(
            "tenir/repair/decide-growth-gone-failing",
            files(
                "decisions/1-gone.yaml".into(),
                decision("growth/gone", false),
            ),
            bot,
        ),
    ];
    let stays = [
        // Of a workload the record holds.
        setup.open(
            &format!("tenir/prove/growth/nosy-{twelve}"),
            files(log("prove-growth-nosy"), entry("growth/nosy")),
            bot,
        ),
        setup.open(
            "tenir/repair/repair-growth-nosy-1",
            files(log("repair-growth-nosy-1"), entry("growth/nosy")),
            bot,
        ),
        setup.open(
            "tenir/repair/decide-growth-nosy-failing",
            files(
                "decisions/2-nosy.yaml".into(),
                decision("growth/nosy", false),
            ),
            bot,
        ),
        // Pushed to, so that it seems to be about another workload.
        setup.open(
            "tenir/repair/decide-growth-nosy-memory",
            files(
                "decisions/3-nosy.yaml".into(),
                decision("growth/gone", false),
            ),
            bot,
        ),
        // A person answered it.
        setup.open(
            "tenir/repair/decide-growth-gone-memory",
            files(
                "decisions/4-gone.yaml".into(),
                decision("growth/gone", true),
            ),
            bot,
        ),
        // It does not read, so it may hold an answer.
        setup.open(
            "tenir/repair/decide-growth-gone-reach",
            files("decisions/5-gone.yaml".into(), b"answer: [\n".to_vec()),
            bot,
        ),
        // Someone else's, on a branch named as Tenir names its own.
        setup.open(
            &format!("tenir/place/growth/left-{twelve}"),
            files("docs/a.md".into(), b"a\n".to_vec()),
            "mallory",
        ),
        // Tenir's, but not from a branch of its changes.
        setup.open(
            "other/place",
            files("docs/b.md".into(), b"b\n".to_vec()),
            bot,
        ),
    ];
    setup.keeper.tick().await;
    for change in &gone {
        let said = setup.withdrawn(change).await;
        assert!(
            said.as_ref().is_some_and(|s| s.contains("growth/gone")),
            "{}: {said:?}",
            change.branch
        );
    }
    for change in &stays {
        assert_eq!(setup.withdrawn(change).await, None, "{}", change.branch);
    }
}

/// The change that takes off a workload the record accepts again is
/// withdrawn, with why, and nothing comes off. That is nobody's no:
/// retired again, the workload comes off in a new change.
#[tokio::test]
async fn a_change_taking_off_a_workload_accepted_again_is_withdrawn() {
    let setup = setup_on(&two());
    let off = setup.taking_off().await;
    setup.commit(
        &BTreeMap::from([(NOSY.to_owned(), two()[NOSY].clone())]),
        "Accept nosy again",
    );
    setup.keeper.tick().await;
    let said = setup.withdrawn(&off).await.expect("withdrawn");
    assert!(
        said.contains(
            "It takes growth/nosy off the platform, and the record accepts growth/nosy again."
        ),
        "{said}"
    );
    setup.takes_nothing_off().await;
    assert_eq!(setup.placed_on_main(), ["growth/nosy", "growth/triage"]);

    setup.commit(
        &BTreeMap::from([(NOSY.to_owned(), None)]),
        "Retire nosy again",
    );
    let again = setup.opens(TAKE_OFF).await;
    assert_ne!(again.number, off.number);
}

/// The change that takes off a workload that main no longer places, since
/// a person took it off by hand, is withdrawn, and nothing more comes off.
/// Put back by hand, the workload comes off in a new change.
#[tokio::test]
async fn a_change_taking_off_a_workload_main_no_longer_places_is_withdrawn() {
    let setup = setup_on(&two());
    let off = setup.taking_off().await;
    let status = setup.keeper.host.change(&off).await.unwrap();
    let (at, _) = Snapshot::from_git(&setup.bare, &status.head.0).unwrap();
    let (before, _) = Snapshot::from_git(&setup.bare, "main").unwrap();
    let as_of = |of: &Snapshot| -> Files {
        status
            .paths
            .iter()
            .map(|p| (p.clone(), of.files.get(p).cloned()))
            .collect()
    };
    setup.commit(&as_of(&at), "Take nosy off by hand");
    assert_eq!(setup.placed_on_main(), ["growth/triage"]);
    setup.keeper.tick().await;
    let said = setup.withdrawn(&off).await.expect("withdrawn");
    assert!(
        said.contains(
            "It takes growth/nosy off the platform, and main no longer places growth/nosy on lab."
        ),
        "{said}"
    );
    setup.takes_nothing_off().await;

    setup.commit(&as_of(&before), "Put nosy back by hand");
    assert_eq!(setup.placed_on_main(), ["growth/nosy", "growth/triage"]);
    let again = setup.opens(TAKE_OFF).await;
    assert_ne!(again.number, off.number);
}

/// The change that takes off a workload that main places and the record
/// does not accept stays: while main moves on, and while the record holds
/// the workload again, declared but not accepted. Once its gate passes, it
/// merges, and the workload is off.
#[tokio::test]
async fn a_change_taking_off_a_workload_still_to_come_off_stays() {
    let setup = setup_on(&two());
    let off = setup.taking_off().await;
    setup.notes();
    setup.keeper.tick().await;
    assert_eq!(setup.withdrawn(&off).await, None, "main moved on");

    let accepted = String::from_utf8(two()[NOSY].clone().unwrap()).unwrap();
    let declared: String = accepted
        .lines()
        .filter(|line| !line.starts_with("allocation:"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_ne!(declared, accepted);
    setup.commit(
        &BTreeMap::from([(NOSY.to_owned(), Some(declared.into_bytes()))]),
        "Declare nosy again",
    );
    let (record, errors) = Snapshot::from_git(&setup.bare, "main").unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(
        record
            .workloads
            .contains_key(&WorkloadRef::parse("growth/nosy").unwrap())
    );
    setup.keeper.tick().await;
    assert_eq!(setup.withdrawn(&off).await, None, "declared, not accepted");

    setup.passes.store(true, Ordering::SeqCst);
    let merged = setup.keeper.tick().await;
    assert!(
        matches!(merged, Status::Merged { change, .. } if change == off.number),
        "{merged:?}"
    );
    assert_eq!(setup.placed_on_main(), ["growth/triage"]);
}

/// By its branch: Tenir's change that takes off a workload the record
/// accepts, or one that main does not place, is withdrawn. One that brings
/// a decision a person answered stays, and so do one by anyone else and
/// one whose branch names no workload.
#[tokio::test]
async fn a_change_taking_off_nothing_is_withdrawn_unless_a_person_answered() {
    let setup = setup();
    let files = |path: &str, bytes: &[u8]| -> Files {
        BTreeMap::from([(path.to_owned(), Some(bytes.to_vec()))])
    };
    let bot = "tenir[bot]";
    let accepted = setup.open("tenir/unplace/growth/nosy", files("docs/a.md", b"a\n"), bot);
    let unplaced = setup.open("tenir/unplace/growth/gone", files("docs/b.md", b"b\n"), bot);
    let stays = [
        setup.open(
            "tenir/unplace/growth/asked",
            files("decisions/1-asked.yaml", &decision("growth/asked", true)),
            bot,
        ),
        setup.open(
            "tenir/unplace/growth/left",
            files("docs/c.md", b"c\n"),
            "mallory",
        ),
        setup.open("tenir/unplace/nobody", files("docs/d.md", b"d\n"), bot),
    ];
    setup.keeper.tick().await;
    let said = setup.withdrawn(&accepted).await.expect("accepted");
    assert!(
        said.contains("the record accepts growth/nosy again"),
        "{said}"
    );
    let said = setup.withdrawn(&unplaced).await.expect("not placed");
    assert!(
        said.contains("main no longer places growth/gone on lab"),
        "{said}"
    );
    for change in &stays {
        assert_eq!(setup.withdrawn(change).await, None, "{}", change.branch);
    }
}

/// While ops hold Tenir, it withdraws nothing.
#[tokio::test]
async fn nothing_is_withdrawn_while_ops_hold_tenir() {
    let setup = setup();
    let placement = setup.placed().await;
    let charter = String::from_utf8(tree()["charter/lab.yaml"].clone().unwrap()).unwrap();
    assert!(charter.contains("state: active"), "{charter}");
    setup.commit(
        &BTreeMap::from([
            (
                "charter/lab.yaml".to_owned(),
                Some(charter.replace("state: active", "state: held").into_bytes()),
            ),
            (NOSY.to_owned(), None),
        ]),
        "Hold",
    );
    assert!(matches!(setup.keeper.tick().await, Status::Held { .. }));
    assert_eq!(setup.withdrawn(&placement).await, None);
}

/// Main is moved back past the commit an open change was made on: merging
/// the change would bring that history back, so it is withdrawn even when
/// its gate passed, and opened again on main as it is.
#[tokio::test]
async fn a_change_made_on_a_commit_main_no_longer_holds_is_withdrawn() {
    let setup = setup();
    let first = setup.head().await;
    setup.notes();
    let base = setup.head().await;
    let placement = setup.placed().await;
    // Main moved on, and back to the very commit it was made on.
    setup.keeper.host.local.move_main(&base).unwrap();
    assert!(
        matches!(setup.keeper.tick().await, Status::Waiting { change, .. } if change == placement.number)
    );
    assert_eq!(setup.withdrawn(&placement).await, None);

    setup.keeper.host.local.move_main(&first).unwrap();
    setup.passes.store(true, Ordering::SeqCst);
    let again = setup.keeper.tick().await;
    let said = setup.withdrawn(&placement).await.expect("withdrawn");
    assert!(
        said.contains("made on a commit that main no longer holds"),
        "{said}"
    );
    assert!(
        matches!(&again, Status::Opened { change, title } if title == "Place growth/nosy on lab" && *change != placement.number),
        "{again:?}"
    );
    let (record, _) = Snapshot::from_git(&setup.bare, "main").unwrap();
    assert!(!record.files.contains_key("docs/notes.md"), "not back");
}

/// A host that cannot say where a change was made, or that answers with an
/// error, withdraws nothing, and the keeper waits as before.
#[tokio::test]
async fn in_doubt_a_change_stays() {
    for says in [Says::Nothing, Says::Error] {
        let mut setup = setup();
        let first = setup.head().await;
        setup.notes();
        let placement = setup.placed().await;
        setup.keeper.host.local.move_main(&first).unwrap();
        setup.keeper.host.says = says;
        setup.keeper.tick().await;
        assert_eq!(setup.withdrawn(&placement).await, None);
        // An error is not kept as an answer.
        if matches!(says, Says::Error) {
            setup.keeper.host.says = Says::Truth;
            setup.keeper.tick().await;
            assert!(setup.withdrawn(&placement).await.is_some());
        }
    }
}

/// A decision about a refused commit stays while the keeper cannot read
/// main's history, when someone else opened it, and when a person answered
/// it; without any of those, and with the commit gone, it is withdrawn.
#[tokio::test]
async fn a_decision_about_a_commit_main_never_held_is_withdrawn_unless_in_doubt() {
    let mut setup = setup();
    let decided = |id: &str, answered: bool| -> Files {
        BTreeMap::from([(
            format!("decisions/{id}.yaml"),
            Some(decision("growth/nosy", answered)),
        )])
    };
    let gone = "0123456789ab";
    let theirs = setup.open(
        "tenir/repair/decide-refused-1123456789ab",
        decided("1-refused", false),
        "mallory",
    );
    let answered = setup.open(
        "tenir/repair/decide-refused-2123456789ab",
        decided("2-refused", true),
        "tenir[bot]",
    );
    let unnamed = setup.open(
        "tenir/repair/decide-refused-",
        decided("3-refused", false),
        "tenir[bot]",
    );
    let held = setup.open(
        &format!(
            "tenir/repair/decide-refused-{}",
            &setup.head().await.0[..12]
        ),
        decided("4-refused", false),
        "tenir[bot]",
    );
    let left = setup.open(
        &format!("tenir/repair/decide-refused-{gone}"),
        decided("5-refused", false),
        "tenir[bot]",
    );
    setup.keeper.source.history = false;
    setup.keeper.tick().await;
    assert_eq!(setup.withdrawn(&left).await, None, "no history to read");

    setup.keeper.source.history = true;
    // A branch that a person names as the commit answers nothing.
    setup.open(gone, BTreeMap::new(), "mallory");
    setup.keeper.tick().await;
    let said = setup.withdrawn(&left).await.expect("withdrawn");
    assert!(said.contains(gone), "{said}");
    for change in [&theirs, &answered, &unnamed, &held] {
        assert_eq!(setup.withdrawn(change).await, None, "{}", change.branch);
    }
}

/// The way back from a closed placement is to reopen it. The status says
/// so, and names it.
#[tokio::test]
async fn a_closed_placement_goes_on_once_it_is_reopened() {
    let setup = setup();
    let placement = setup.placed().await;
    setup.keeper.host.local.close(&placement).unwrap();
    for _ in 0..2 {
        let status = setup.keeper.tick().await;
        assert!(!matches!(status, Status::Opened { .. }), "{status:?}");
    }
    let closed = setup.keeper.closed.lines();
    assert_eq!(closed.len(), 1, "{closed:#?}");
    assert_eq!(closed[0].number, Some(placement.number));
    assert_eq!(closed[0].title, "Place growth/nosy on lab");
    assert_eq!(
        closed[0].way_back,
        format!(
            "#{} was closed without a merge. To let Tenir go on, reopen it. If GitHub cannot, because its branch was deleted, use \"Restore branch\" on the pull request first.",
            placement.number
        )
    );

    setup.keeper.host.local.reopen(&placement).unwrap();
    setup.passes.store(true, Ordering::SeqCst);
    let merged = setup.keeper.tick().await;
    assert!(
        matches!(merged, Status::Merged { change, .. } if change == placement.number),
        "{merged:?}"
    );
    assert!(setup.keeper.closed.lines().is_empty(), "closed no more");
}

/// A placement a person closed whose branch is deleted stays closed in an
/// unbroken history: the branch is restored, and then it reopens.
#[tokio::test]
async fn a_closed_placement_whose_branch_is_deleted_stays_closed() {
    let setup = setup();
    let placement = setup.placed().await;
    let status = setup.keeper.host.change(&placement).await.unwrap();
    setup.keeper.host.local.close(&placement).unwrap();
    setup
        .keeper
        .host
        .delete_branch(&status.change.branch)
        .await
        .unwrap();
    for _ in 0..2 {
        let next = setup.keeper.tick().await;
        assert!(!matches!(next, Status::Opened { .. }), "{next:?}");
    }
    assert!(setup.keeper.host.local.reopen(&placement).is_err());
    let restored = format!("refs/heads/{}", status.change.branch);
    tenir_githost::repo::run(&setup.bare, &["update-ref", &restored, &status.head.0]).unwrap();
    setup.keeper.host.local.reopen(&placement).unwrap();
    setup.passes.store(true, Ordering::SeqCst);
    let merged = setup.keeper.tick().await;
    assert!(matches!(merged, Status::Merged { .. }), "{merged:?}");
}
