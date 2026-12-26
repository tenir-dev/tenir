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

use k8s_openapi::api::batch::v1::Job;
use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine, ObjectRef, ObjectsApplied, Target};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::{Identity, Workdir};
use tenir_githost::{Brought, ChangeRef, Files, Gate, GitHost, NewChange, Revision};
use tenir_keeper::accepted::{Judge, cause};
use tenir_keeper::service::on_cluster::{Answer, OnCluster, Shown};
use tenir_keeper::{GitDir, Keeper, NoChecks, Status};
use tenir_packs::Index;
use tenir_record::{Name, RecordError, Snapshot};

mod who_brought;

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

/// Argo CD, as the keeper sees it: applications that apply the commit they
/// are pinned to. One that it does not hold is missing.
#[derive(Clone, Default)]
struct Argo {
    at: Arc<Mutex<BTreeMap<String, String>>>,
    pins: Arc<Mutex<Vec<(String, String)>>>,
    /// Whether the cluster has the applications at all.
    missing: bool,
    /// The one commit whose sync has ended. It has compared every other.
    ended: Option<String>,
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

    async fn objects_applied(
        &self,
        _app: &AppRef,
        revision: &str,
        _objects: &[ObjectRef],
    ) -> Result<ObjectsApplied, tenir_cluster::Error> {
        Ok(ObjectsApplied {
            succeeded: self.ended.as_deref() == Some(revision),
            left: Some(Vec::new()),
            ..ObjectsApplied::default()
        })
    }

    async fn target(&self, app: &AppRef) -> Result<Target, tenir_cluster::Error> {
        if self.missing || !self.at.lock().unwrap().contains_key(&app.name) {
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
    with_gate(name, argo, Box::new(|_| Gate::Passed))
}

/// The same, with the check that `gate` is.
fn with_gate(name: &str, argo: impl Fn(&str) -> Argo, gate: Box<GateFn>) -> Setup {
    let files = tree(&fixtures().join("records/trees").join(name));
    of_files(&files, argo, gate)
}

/// The same, of a record's files.
fn of_files(files: &Files, argo: impl Fn(&str) -> Argo, gate: Box<GateFn>) -> Setup {
    let dir = TempDir::new().unwrap();
    let host = LocalHost::create(
        dir.path(),
        files,
        "tenir[bot]",
        identity("tenir[bot]"),
        gate,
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

/// A platform that can serve a model has a third application, which the
/// keeper pins as it does the other two.
#[tokio::test]
async fn the_models_application_is_pinned_where_there_is_one() {
    let setup = over("lab", |first| {
        let argo = Argo::pinned_to(first);
        argo.at
            .lock()
            .unwrap()
            .insert("tenir-models".into(), "main".into());
        argo
    });
    setup.keeper.tick().await;
    assert_eq!(
        setup.argo.pins(),
        [("tenir-models".to_owned(), setup.first.clone())]
    );
}

/// The application for what models run on is pinned as the others are, before
/// the models', which need it. One that Argo CD has not made yet holds up
/// none of them: it comes with the commit that is pinned.
#[tokio::test]
async fn the_application_of_what_models_run_on_is_pinned_and_not_waited_for() {
    let after = |has_it: bool| async move {
        let setup = over("lab", |first| {
            let argo = Argo::pinned_to(first);
            let mut at = argo.at.lock().unwrap();
            for app in at.values_mut() {
                *app = "main".into();
            }
            if has_it {
                at.insert("tenir-serving".into(), "main".into());
            }
            at.insert("tenir-models".into(), "main".into());
            drop(at);
            argo
        });
        let status = setup.keeper.tick().await;
        assert!(!matches!(status, Status::Failed { .. }), "{status:?}");
        let pins = setup.argo.pins();
        assert!(pins.iter().all(|(_, at)| *at == setup.first), "{pins:?}");
        pins.into_iter().map(|(app, _)| app).collect::<Vec<_>>()
    };
    assert_eq!(
        after(true).await,
        [
            "tenir-system",
            "tenir-apps",
            "tenir-serving",
            "tenir-models"
        ]
    );
    assert_eq!(
        after(false).await,
        ["tenir-system", "tenir-apps", "tenir-models"]
    );
}

/// One that is gone by another hand while the platform has one of the four:
/// the log says so, and the others are pinned as ever.
#[tokio::test]
async fn the_log_says_that_the_application_of_what_models_run_on_is_gone() {
    let said = |has_one: bool, ended: bool| async move {
        let mut files = tree(&fixtures().join("records/trees/lab"));
        if has_one {
            let platform = files.get_mut("platform/lab/platform.yaml").unwrap();
            let text = String::from_utf8(platform.clone().unwrap()).unwrap();
            let text = text.replacen(
                "\ncomponents:\n",
                "\ncomponents:\n  - { name: prometheus, pack: prometheus, version: v3.17.0, reason: Models need it. }\n",
                1,
            );
            *platform = Some(text.into_bytes());
        }
        let argo = |first: &str| {
            let mut argo = Argo::pinned_to(first);
            argo.ended = ended.then(|| first.to_owned());
            argo.at
                .lock()
                .unwrap()
                .insert("tenir-models".into(), "main".into());
            argo
        };
        let setup = of_files(&files, argo, Box::new(|_| Gate::Passed));
        let status = setup.keeper.tick().await;
        assert!(!matches!(status, Status::Failed { .. }), "{status:?}");
        assert!(
            setup
                .argo
                .pins()
                .contains(&("tenir-models".to_owned(), setup.first.clone()))
        );
        let said = setup.keeper.said();
        said.iter().any(|line| {
            line.starts_with("application argocd/tenir-serving is not on the cluster, though")
        })
    };
    assert!(said(true, true).await);
    // Argo CD has compared the commit, and its sync still brings it.
    assert!(!said(true, false).await);
    assert!(!said(false, true).await);
}

/// An application that is gone holds models alone, also once the record
/// holds one: the other two are pinned, and the keeper goes on with its plan.
#[tokio::test]
async fn a_models_application_that_is_gone_holds_up_nothing_else() {
    let mut files = tree(&fixtures().join("records/trees/lab"));
    let model = "platform/lab/models/support/assistant/version.yaml";
    files.insert(model.into(), Some(b"kind: LLMInferenceService\n".to_vec()));
    let setup = of_files(
        &files,
        |_| Argo::pinned_to("main"),
        Box::new(|_| Gate::Passed),
    );
    let status = setup.keeper.tick().await;
    assert!(matches!(status, Status::Opened { .. }), "{status:?}");
    assert_eq!(
        setup.argo.pins(),
        [
            ("tenir-system".to_owned(), setup.first.clone()),
            ("tenir-apps".to_owned(), setup.first.clone()),
        ]
    );
}

/// A cluster of services, none of which is looked at here.
struct NoServices;

impl OnCluster for NoServices {
    fn shown<'a>(&'a self, _: &'a Name) -> Answer<'a, Shown> {
        Box::pin(async { Ok(Shown::default()) })
    }

    fn is_taken<'a>(&'a self, _: &'a Name) -> Answer<'a, bool> {
        Box::pin(async { Ok(false) })
    }

    fn scales(&self) -> Answer<'_, bool> {
        Box::pin(async { Ok(false) })
    }

    fn guarded<'a>(&'a self, _: &'a Name) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn start<'a>(&'a self, _: &'a Name, _: &'a Job) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn delete<'a>(&'a self, _: &'a Name, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// A build that runs services pins their application where there is one, and
/// goes on without it where a cluster was set up before them.
#[tokio::test]
async fn the_services_application_is_pinned_and_not_waited_for() {
    for (runs, has_it, pinned) in [
        (true, true, vec!["tenir-services"]),
        (true, false, vec![]),
        (false, true, vec![]),
    ] {
        let mut setup = over("lab", |first| {
            let argo = Argo::pinned_to(first);
            if has_it {
                let mut at = argo.at.lock().unwrap();
                at.insert("tenir-services".into(), "main".into());
            }
            argo
        });
        if runs {
            setup.keeper.services.on = Some(Arc::new(NoServices));
        }
        let status = setup.keeper.tick().await;
        assert!(!matches!(status, Status::Failed { .. }), "{status:?}");
        let pins = setup.argo.pins();
        let pins: Vec<&str> = pins.iter().map(|(app, _)| app.as_str()).collect();
        assert_eq!(pins, pinned, "{runs} {has_it}");
    }
}

/// Where the record itself brings the application, Argo CD makes it once it
/// applies the commit: waiting for it first would hold that very commit.
#[tokio::test]
async fn an_application_that_the_record_brings_does_not_hold_the_commit_that_brings_it() {
    let mut files = tree(&fixtures().join("records/trees/lab"));
    let model = "platform/lab/models/support/assistant/version.yaml";
    files.insert(model.into(), Some(b"kind: LLMInferenceService\n".to_vec()));
    let applications = "platform/lab/system/argo-cd/applications.yaml";
    let mut text = files
        .get(applications)
        .cloned()
        .flatten()
        .unwrap_or_default();
    text.extend_from_slice(b"---\nkind: Application\nmetadata:\n  name: tenir-models\n");
    files.insert(applications.into(), Some(text));
    let setup = of_files(&files, Argo::pinned_to, Box::new(|_| Gate::Passed));
    let status = setup.keeper.tick().await;
    assert!(
        !matches!(&status, Status::Failed { error, .. } if error.contains("tenir-models")),
        "{status:?}"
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
        from: None,
        made_on: None,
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
            from: None,
            made_on: None,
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

/// The same record, where each pull request of Tenir's waits for a person.
fn waiting() -> Setup {
    let mut setup = with_gate("lab", Argo::pinned_to, Box::new(|_| Gate::Pending));
    setup.keeper.ask_again_for = Duration::ZERO;
    setup
}

/// A commit the gate refuses, pushed to main, and the pull request of the
/// decision about it, which waits for a person.
async fn refused_and_asked(setup: &Setup) -> (String, ChangeRef) {
    refused_as(setup, "Edit the installer's access").await
}

/// The same, with the commit's message.
async fn refused_as(setup: &Setup, message: &str) -> (String, ChangeRef) {
    let bad = push(&setup.bare, &case("hand-edited-generated"), message);
    let status = setup.keeper.tick().await;
    let Status::Opened { change, title } = &status else {
        panic!("no decision opened: {status:?}");
    };
    assert!(title.contains(&bad[..12]), "{title}");
    let open = setup.keeper.host.all_open_changes().await.unwrap();
    let open = open
        .into_iter()
        .find(|c| c.change.number == *change)
        .unwrap();
    (bad, open.change)
}

async fn is_open(setup: &Setup, change: &ChangeRef) -> bool {
    setup.keeper.host.change(change).await.unwrap().state == tenir_githost::State::Open
}

/// Whether Tenir said on `change` that it closes it.
async fn withdrawn(setup: &Setup, change: &ChangeRef) -> bool {
    setup
        .keeper
        .host
        .comments(change)
        .await
        .unwrap()
        .iter()
        .any(|c| c.body.starts_with(tenir_keeper::branch::CLOSED_BY_TENIR))
}

/// Main is moved back past a refused commit while the decision about it is
/// open: nothing is left to decide, so Tenir withdraws it and goes on. The
/// same commit on main again is asked about again.
#[tokio::test]
async fn a_decision_about_a_commit_main_no_longer_holds_is_withdrawn() {
    let setup = waiting();
    let (bad, asked) = refused_and_asked(&setup).await;
    let status = setup.keeper.tick().await;
    assert!(refused(&status).is_some(), "{status:?}");
    assert!(is_open(&setup, &asked).await, "main holds the commit");

    let host = &setup.keeper.host;
    host.move_main(&Revision(setup.first.clone())).unwrap();
    let status = setup.keeper.tick().await;
    assert!(!is_open(&setup, &asked).await);
    assert!(withdrawn(&setup, &asked).await);
    assert!(
        refused(&status).is_none()
            && !matches!(&status, Status::Waiting { change, .. } if *change == asked.number),
        "{status:?}"
    );

    host.move_main(&Revision(bad.clone())).unwrap();
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { change, title } if *change != asked.number && title.contains(&bad[..12])),
        "{status:?}"
    );
}

/// Another commit is refused after main was moved back past the first: the
/// first decision is withdrawn and the second opens.
#[tokio::test]
async fn the_decision_about_a_lost_commit_gives_way_to_the_next() {
    let setup = waiting();
    let (_, asked) = refused_and_asked(&setup).await;
    setup
        .keeper
        .host
        .move_main(&Revision(setup.first.clone()))
        .unwrap();
    let (_, next) = refused_as(&setup, "Edit it once more").await;
    assert!(!is_open(&setup, &asked).await);
    assert!(is_open(&setup, &next).await);
}

/// A refused commit that main holds keeps its decision: while main is
/// refused, whatever was pushed to the decision's branch, and after a later
/// commit put main right.
#[tokio::test]
async fn a_decision_about_a_commit_main_holds_stays() {
    let setup = waiting();
    let (_, asked) = refused_and_asked(&setup).await;
    // A person rewrites the decision as if it were about another commit.
    let status = setup.keeper.host.change(&asked).await.unwrap();
    let path = status.paths[0].clone();
    let (at_head, _) = Snapshot::from_git(&setup.bare, &status.head.0).unwrap();
    let text = String::from_utf8(at_head.files[&path].clone()).unwrap();
    let rewritten = text
        .lines()
        .map(|l| match l.starts_with("cause:") {
            true => format!("cause: refused/{}", "0".repeat(40)),
            false => l.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(rewritten.trim(), text.trim());
    setup
        .keeper
        .host
        .push_to_change_as(
            &asked,
            BTreeMap::from([(path, Some(rewritten.into_bytes()))]),
            "mallory",
        )
        .unwrap();
    let status = setup.keeper.tick().await;
    assert!(refused(&status).is_some(), "{status:?}");
    assert!(is_open(&setup, &asked).await);

    let record = fixtures().join("records/trees/lab");
    let back: Files = tree(&record)
        .into_iter()
        .filter(|(path, _)| case("hand-edited-generated").contains_key(path))
        .collect();
    assert!(!back.is_empty());
    push(&setup.bare, &back, "Put it back");
    let status = setup.keeper.tick().await;
    assert!(refused(&status).is_none(), "main passes again: {status:?}");
    assert!(is_open(&setup, &asked).await, "main still holds the commit");
    assert!(!withdrawn(&setup, &asked).await);
}

/// While main holds a commit whose files do not read, a workload that the
/// record does not show may well be there: nothing about it is withdrawn.
#[tokio::test]
async fn nothing_is_withdrawn_by_a_record_that_does_not_read() {
    let setup = waiting();
    let placement = setup
        .keeper
        .host
        .open_change_as(
            NewChange {
                branch: format!("tenir/place/growth/release-notes-{}", "d".repeat(12)),
                title: "Place growth/release-notes on lab".into(),
                body: String::new(),
                files: BTreeMap::from([("docs/a.md".to_owned(), Some(b"a\n".to_vec()))]),
            },
            "tenir[bot]",
        )
        .unwrap();
    let path = "workloads/growth/release-notes/workload.yaml".to_owned();
    assert!(tree(&fixtures().join("records/trees/lab")).contains_key(&path));
    let broken = BTreeMap::from([(path, Some(b"kind: [\n".to_vec()))]);
    push(&setup.bare, &broken, "Break the workload");
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.contains("did not pass the gate")),
        "{status:?}"
    );
    assert!(is_open(&setup, &placement).await);
    assert!(!withdrawn(&setup, &placement).await);
}

/// The way back from a closed decision is to reopen it: the status names
/// it, and Tenir merges it once its check passes.
#[tokio::test]
async fn a_closed_decision_goes_on_once_it_is_reopened() {
    use std::sync::atomic::{AtomicBool, Ordering};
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
    let mut setup = with_gate("lab", Argo::pinned_to, gate);
    setup.keeper.ask_again_for = Duration::ZERO;
    let (bad, asked) = refused_and_asked(&setup).await;
    setup.keeper.host.close(&asked).unwrap();
    let status = setup.keeper.tick().await;
    assert!(refused(&status).is_some(), "not asked again: {status:?}");
    let closed = setup.keeper.closed.lines();
    assert!(
        closed
            .iter()
            .any(|l| l.number == Some(asked.number) && l.way_back.contains("reopen it")),
        "{closed:#?}"
    );

    setup.keeper.host.reopen(&asked).unwrap();
    passes.store(true, Ordering::SeqCst);
    let status = setup.keeper.tick().await;
    assert!(
        matches!(status, Status::Merged { change, .. } if change == asked.number),
        "{status:?}"
    );
    assert!(decision_about(&setup.bare, &bad).is_some());
}
