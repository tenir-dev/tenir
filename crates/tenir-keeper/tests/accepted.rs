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
use std::time::Duration;

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, Target};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{Brought, ChangeRef, Files, Gate, GitHost, NewChange};
use tenir_keeper::accepted::{Judge, cause};
use tenir_keeper::{GitDir, Keeper, NoChecks, Status};
use tenir_packs::Index;
use tenir_record::{Name, RecordError, Snapshot};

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
    /// Whether the cluster has the applications at all.
    missing: bool,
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
        if self.missing {
            return Err(tenir_cluster::Error::Missing(format!(
                "application {}/{}",
                app.namespace, app.name
            )));
        }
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
/// pinned to its first commit. The host says at once all it will say of who
/// brought a commit, so the keeper asks once.
fn setup() -> Setup {
    let mut setup = over("lab", Argo::pinned_to);
    setup.keeper.ask_again_for = Duration::ZERO;
    setup
}

/// The same with the keeper's own wait, for a host that answers late.
fn patient() -> Setup {
    over("lab", Argo::pinned_to)
}

/// The record `name` and the Argo CD that `argo` makes of its first commit.
fn over(name: &str, argo: impl Fn(&str) -> Argo) -> Setup {
    let dir = TempDir::new().unwrap();
    let files = tree(&fixtures().join("records/trees").join(name));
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
    let argo = argo(&first);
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

fn unnamed(status: &Status) -> Option<(&str, &str)> {
    match status {
        Status::Unnamed { revision, applied } => Some((revision, applied)),
        _ => None,
    }
}

/// Who pushed a commit straight to main, as GitHub's activity says it.
fn pushed_by(login: &str) -> Option<Brought> {
    Some(Brought {
        actor: login.into(),
        pushers: Some(vec![login.into()]),
        approvals: Vec::new(),
        at: Some(tenir_keeper::now()),
        change: None,
    })
}

/// How many pull requests are open.
async fn open(setup: &Setup) -> usize {
    setup.keeper.host.all_open_changes().await.unwrap().len()
}

/// As GitHub did: alice's own declaration is merged, and the host ties the
/// commit to its pull request only after the keeper first asked.
#[tokio::test]
async fn a_host_that_answers_late_is_asked_again_and_nothing_is_refused() {
    let setup = patient();
    let declared = merge(
        &setup,
        "declare/summarizer",
        case("owner-declares"),
        "alice",
    )
    .await;
    for nothing in [
        None,
        // An answer without a person is none.
        Some(Brought {
            actor: String::new(),
            pushers: None,
            approvals: Vec::new(),
            at: None,
            change: None,
        }),
    ] {
        setup.keeper.host.say_brought(&declared, nothing);
        for _ in 0..2 {
            let status = setup.keeper.tick().await;
            assert_eq!(
                unnamed(&status),
                Some((declared.as_str(), setup.first.as_str())),
                "{status:?}"
            );
            assert_eq!(open(&setup).await, 0, "no decision");
            assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());
        }
    }
    // A push it has not named whole: the person, and not who pushed.
    let part = Brought {
        pushers: None,
        ..pushed_by("alice").unwrap()
    };
    setup.keeper.host.say_brought(&declared, Some(part));
    let status = setup.keeper.tick().await;
    assert!(unnamed(&status).is_some(), "{status:?}");

    setup.keeper.host.say_what_it_knows(&declared);
    let status = setup.keeper.tick().await;
    assert!(
        refused(&status).is_none() && unnamed(&status).is_none(),
        "{status:?}"
    );
    assert_eq!(setup.argo.applies("tenir-system"), declared);
    assert_eq!(setup.argo.applies("tenir-apps"), declared);
    let (record, _) = Snapshot::from_git(&setup.bare, "main").unwrap();
    assert!(
        record
            .decisions
            .iter()
            .all(|(_, d)| d.cause != cause(&declared))
    );
}

/// A commit that would pass as nobody's waits too: named, it could be
/// Tenir's own, which a held charter forbids.
#[tokio::test]
async fn a_commit_that_needs_nobody_waits_for_a_name_too() {
    let mut setup = patient();
    let notes = BTreeMap::from([("docs/notes.md".to_owned(), Some(b"More notes.\n".to_vec()))]);
    let pushed = push(&setup.bare, &notes, "Notes");
    let nobody = Brought {
        actor: String::new(),
        ..pushed_by("").unwrap()
    };
    for said in [None, Some(nobody)] {
        setup.keeper.host.say_brought(&pushed, said);
        let status = setup.keeper.tick().await;
        assert!(unnamed(&status).is_some(), "{status:?}");
        assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());
    }
    setup.keeper.ask_again_for = Duration::ZERO;
    setup.keeper.tick().await;
    assert_eq!(setup.argo.applies("tenir-system"), pushed);
}

/// A host that never answers: after the wait nobody vouches for the commit,
/// and one decision opens. Were the host to answer after all, with Tenir's
/// decision merged on top, each commit is judged by its own pull request and
/// nothing said before holds the cluster back.
#[tokio::test]
async fn a_host_that_never_answers_refuses_after_the_wait_and_an_answer_still_counts() {
    let mut setup = patient();
    let declared = merge(
        &setup,
        "declare/summarizer",
        case("owner-declares"),
        "alice",
    )
    .await;
    setup.keeper.host.say_brought(&declared, None);
    assert!(unnamed(&setup.keeper.tick().await).is_some());

    setup.keeper.ask_again_for = Duration::ZERO;
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. }
            if title.contains(&declared[..12]) && title.contains("named nobody")),
        "{status:?}"
    );
    assert!(matches!(setup.keeper.tick().await, Status::Merged { .. }));
    let decided = head(&setup.bare);
    for _ in 0..2 {
        let status = setup.keeper.tick().await;
        assert_eq!(
            refused(&status),
            Some((declared.as_str(), setup.first.as_str())),
            "{status:?}"
        );
    }
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());

    setup.keeper.host.say_what_it_knows(&declared);
    let status = setup.keeper.tick().await;
    assert_eq!(setup.argo.applies("tenir-system"), decided, "{status:?}");
    assert_eq!(setup.argo.applies("tenir-apps"), decided);
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.contains("ithdraw")),
        "the decision is withdrawn: {status:?}"
    );
}

#[tokio::test]
async fn a_named_push_is_judged_at_once_by_its_pusher() {
    // alice pushes her own team's declaration.
    let setup = patient();
    let pushed = push(&setup.bare, &case("owner-declares"), "Declare");
    setup.keeper.host.say_brought(&pushed, pushed_by("alice"));
    setup.keeper.tick().await;
    assert_eq!(setup.argo.applies("tenir-system"), pushed);

    // mallory, who is in no crew, pushes the same.
    let setup = patient();
    let pushed = push(&setup.bare, &case("owner-declares"), "Declare");
    setup.keeper.host.say_brought(&pushed, pushed_by("mallory"));
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.contains(&pushed[..12])),
        "{status:?}"
    );
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());
}

/// Another person's pull request is refused at once, and what was said of it
/// stands only while the host says the same.
#[tokio::test]
async fn a_refusal_stands_only_while_the_host_says_the_same() {
    let setup = patient();
    let declared = merge(
        &setup,
        "declare/summarizer",
        case("owner-declares"),
        "mallory",
    )
    .await;
    assert!(matches!(setup.keeper.tick().await, Status::Opened { .. }));
    assert!(matches!(setup.keeper.tick().await, Status::Merged { .. }));
    let decided = head(&setup.bare);
    let status = setup.keeper.tick().await;
    assert_eq!(
        refused(&status),
        Some((declared.as_str(), setup.first.as_str())),
        "{status:?}"
    );

    let found = setup
        .keeper
        .host
        .find_change("declare/summarizer")
        .await
        .unwrap()
        .unwrap();
    setup.keeper.host.approve(&found.change, "bob").unwrap();
    setup.keeper.tick().await;
    assert_eq!(setup.argo.applies("tenir-system"), decided);
}

/// Argo CD before the first build: it follows main, and its status repeats
/// `main` in place of a commit, since the record holds nothing at its path.
#[tokio::test]
async fn before_the_first_build_main_is_judged_from_where_it_was_found() {
    let setup = over("empty", |_| Argo::pinned_to("main"));
    let status = setup.keeper.tick().await;
    assert!(
        refused(&status).is_none() && unnamed(&status).is_none(),
        "{status:?}"
    );
    assert_eq!(setup.argo.applies("tenir-system"), setup.first);
    assert_eq!(setup.argo.applies("tenir-apps"), setup.first);

    // A person's own declaration is merged, as the last step before the
    // first build, and the keeper goes on to open the build.
    let path = "workloads/growth/summarizer/workload.yaml";
    let mut files = case("owner-declares");
    let fits = String::from_utf8(files[path].clone().unwrap())
        .unwrap()
        .replace("atOnce: 2", "atOnce: 1");
    files.insert(path.into(), Some(fits.into_bytes()));
    let declared = merge(&setup, "declare/summarizer", files, "alice").await;
    let mut seen = vec![status, setup.keeper.tick().await, setup.keeper.tick().await];
    assert!(
        seen.iter().any(
            |s| matches!(s, Status::Opened { title, .. } if title.starts_with("Build the platform"))
        ),
        "{seen:?}"
    );
    assert_eq!(setup.argo.applies("tenir-system"), declared);

    // And a commit that does not pass is refused there too.
    let bad = push(
        &setup.bare,
        &BTreeMap::from([(
            "platform/lab/system/extra.yaml".to_owned(),
            Some(b"kind: ConfigMap\napiVersion: v1\nmetadata: { name: extra }\n".to_vec()),
        )]),
        "Add an object by hand",
    );
    setup.keeper.host.say_brought(&bad, pushed_by("alice"));
    for _ in 0..3 {
        seen.push(setup.keeper.tick().await);
    }
    assert!(
        seen.iter().any(|s| matches!(s, Status::Refused { .. })),
        "{seen:?}"
    );
    assert_eq!(setup.argo.applies("tenir-system"), declared);
}

/// A cluster without Argo CD's applications: before a platform is on the
/// record the keeper goes on, and after, it says what is missing.
#[tokio::test]
async fn a_cluster_without_argo_cd_is_built_and_never_taken_for_a_built_one() {
    let missing = |_: &str| Argo {
        missing: true,
        ..Argo::default()
    };
    let setup = over("empty", missing);
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.starts_with("Build the platform")),
        "{status:?}"
    );
    let setup = over("lab", missing);
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Failed { error } if error.contains("tenir-system")),
        "{status:?}"
    );
}

/// The keeper with `said` as what the check of a new placement's image
/// says, over the record `built`, whose platform places nothing yet.
fn with_images(said: &Arc<Mutex<Option<String>>>) -> Setup {
    let mut setup = over("built", Argo::pinned_to);
    setup.keeper.ask_again_for = Duration::ZERO;
    let said = Arc::clone(said);
    let lab = Name::new("lab").unwrap();
    setup.keeper.judge = Some(Judge::new(Arc::new(move |base, head| {
        let placed = |s: &Snapshot| s.platforms.get(&lab).map_or(0, |p| p.workloads.len());
        let Some(message) = said.lock().unwrap().clone() else {
            return Vec::new();
        };
        if placed(base) == placed(head) {
            return Vec::new();
        }
        vec![RecordError {
            path: "platform/lab/platform.yaml".into(),
            field: "workloads[0].image".into(),
            message,
        }]
    })));
    setup
}

/// Tenir's own placement, approved by ops, merged with its check passed: on
/// GitHub the check reads no image.
async fn place(setup: &Setup) -> String {
    let change = setup
        .keeper
        .host
        .open_change_as(
            NewChange {
                branch: "tenir/place/growth".into(),
                title: "Place growth's workloads".into(),
                body: String::new(),
                files: case("places-a-new-team"),
            },
            "tenir[bot]",
        )
        .unwrap();
    setup.keeper.host.approve(&change, "avery").unwrap();
    setup.keeper.host.merge(&change).await.unwrap();
    head(&setup.bare)
}

const WRAPPED: &str = "ghcr.io/acme/agents/release-notes-agent:wrap-9f2c9f2c9f2c9f2c-8a9764c86e3131b2@sha256:2222222222222222222222222222222222222222222222222222222222222222";

#[tokio::test]
async fn tenir_s_own_placement_whose_wrap_is_wrong_is_refused_and_not_applied() {
    let wrong = format!(
        "{WRAPPED} is not ghcr.io/acme/release-notes-agent@sha256:{} plus exactly the runner layer sha256:{}: layer 2 is sha256:{}, where it should be sha256:{}",
        "9f2c".repeat(16),
        "a".repeat(64),
        "b".repeat(64),
        "a".repeat(64),
    );
    let setup = with_images(&Arc::new(Mutex::new(Some(wrong))));
    let placed = place(&setup).await;

    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.contains(&placed[..12])),
        "{status:?}"
    );
    assert!(matches!(setup.keeper.tick().await, Status::Merged { .. }));
    let (record, _) = Snapshot::from_git(&setup.bare, "main").unwrap();
    let decision = record
        .decisions
        .values()
        .find(|d| d.cause == cause(&placed))
        .expect("a decision");
    assert!(decision.question.contains(WRAPPED), "{}", decision.question);
    assert!(
        decision.question.contains("layer 2 is sha256:"),
        "{}",
        decision.question
    );
    let status = setup.keeper.tick().await;
    assert_eq!(
        refused(&status),
        Some((placed.as_str(), setup.first.as_str())),
        "{status:?}"
    );
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());
    assert_eq!(setup.argo.applies("tenir-apps"), setup.first);
}

/// A registry the cluster cannot read is no reason to apply the commit. The
/// status, which `tenir status` shows, says why, and the keeper asks again:
/// it forgets what it knew, as after its wait, and applies the commit once
/// the registry answers.
#[tokio::test]
async fn a_registry_that_cannot_be_read_holds_the_commit_until_it_can() {
    let unread = format!(
        "{WRAPPED} cannot be checked, so it does not pass: the registry did not give the image"
    );
    let said = Arc::new(Mutex::new(Some(unread)));
    let mut setup = with_images(&said);
    let placed = place(&setup).await;
    assert!(matches!(setup.keeper.tick().await, Status::Opened { .. }));
    assert!(matches!(setup.keeper.tick().await, Status::Merged { .. }));
    let status = setup.keeper.tick().await;
    let Status::Refused { revision, why, .. } = &status else {
        panic!("{status:?}");
    };
    assert_eq!(revision, &placed);
    assert!(
        why.contains(WRAPPED) && why.contains("the registry did not give the image"),
        "{why}"
    );
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());

    *said.lock().unwrap() = None;
    setup.keeper.judge_again_after = Duration::ZERO;
    setup.keeper.tick().await;
    assert_eq!(setup.argo.applies("tenir-apps"), head(&setup.bare));
}
