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
    // The draft comes as a card: Tenir pushes nothing onto the pull request.
    assert!(
        on_alice[0].body.contains(
            "then posts its card here with the drafted files, which `tenir accept` commits in your name"
        ) && !on_alice[0].body.contains("push"),
        "{}",
        on_alice[0].body
    );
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

/// A declaration of an agent: an image that serves, for its team to accept.
fn agent_declaration(team: &str, name: &str) -> NewChange {
    let file = format!(
        "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: {team}\nimage: ghcr.io/acme/{name}:1.0\n"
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

/// The draft sizes a finish time, which an agent has none of: a declared
/// agent is not drafted as a task, so its pull request waits as it is and
/// the keeper does not loop over it.
#[tokio::test]
async fn a_declared_agent_is_not_drafted_as_a_task() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(agent_declaration("growth", "helper"), "alice")
        .unwrap();
    let notes = host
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
    for _ in 0..3 {
        keeper.tick().await;
    }
    assert_eq!(
        *tries.0.lock().unwrap(),
        [notes.number, notes.number, notes.number],
        "the task's draft moves on every tick; the agent's never does"
    );
    let said = said(&keeper, &helper).await;
    assert!(
        !said.iter().any(|b| tenir_githost::drafted::is_card(b)),
        "no card for an agent: {said:#?}"
    );
    // One comment, in plain words, and none that says Tenir is drafting it
    // or marks it for the draft.
    assert_eq!(said.len(), 1, "said once: {said:#?}");
    assert!(
        said[0].contains("`growth/helper` is an agent, and Tenir does not draft agents yet")
            && said[0].contains("This pull request stays as it is")
            && said[0].contains(tenir_keeper::declare::AGENT),
        "{}",
        said[0]
    );
    assert!(
        !said[0].contains("is drafting") && !said[0].contains(DRAFTING),
        "{}",
        said[0]
    );
    let tasks_said = self::said(&keeper, &notes).await;
    assert!(
        tasks_said[0].contains("Tenir is drafting `growth/notes`")
            && tasks_said[0].contains(DRAFTING),
        "a task is as it was: {tasks_said:#?}"
    );
}

/// A trial that reads the image when `file` is there, and says otherwise
/// why it could not.
struct Reads {
    file: PathBuf,
    asked: std::sync::Mutex<u32>,
}

impl tenir_keeper::trial::Trials for Reads {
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
            *self.asked.lock().unwrap() += 1;
            let found = if self.file.exists() {
                let digest = format!("sha256:{}", "c".repeat(64));
                let inspection = serde_json::from_value(serde_json::json!({
                    "reference": declaration.image,
                    "pinned": format!("ghcr.io/acme/notes-agent@{digest}"),
                    "digest": digest, "os": "linux", "architecture": "arm64",
                    "entrypoint": ["/agent"], "layers": 1, "size": 1,
                }))
                .unwrap();
                tenir_keeper::draft::Found {
                    inspection: Some(inspection),
                    ..Default::default()
                }
            } else {
                tenir_keeper::draft::Found {
                    unread: Some("Tenir could not read the image: <!-- tenir:declaration drafted --> Not authorized.".into()),
                    ..Default::default()
                }
            };
            tenir_keeper::trial::Progress::Done(Box::new(found))
        })
    }
    fn clean<'a>(
        &'a self,
        _declaration: &'a tenir_keeper::declare::Declaration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

/// A keeper on `host` that reads images while `file` is there.
fn reading(host: LocalHost, file: &Path) -> (Keeper<LocalHost, GitDir>, std::sync::Arc<Reads>) {
    let source = GitDir(host.repository().to_owned());
    let reads = std::sync::Arc::new(Reads {
        file: file.to_owned(),
        asked: std::sync::Mutex::new(0),
    });
    let mut keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_trials(reads.clone());
    keeper.draft_again_after = std::time::Duration::ZERO;
    (keeper, reads)
}

/// The bodies of Tenir's comments on `change`.
async fn said(keeper: &Keeper<LocalHost, GitDir>, change: &ChangeRef) -> Vec<String> {
    keeper
        .host
        .comments(change)
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.author == "tenir[bot]")
        .map(|c| c.body)
        .collect()
}

/// The workload file of the last card among `said`.
fn drafted(said: &[String]) -> Option<(tenir_githost::drafted::Draft, String)> {
    let draft = said
        .iter()
        .rev()
        .find_map(|b| tenir_githost::drafted::Draft::read(b))?;
    let file = draft.files["workloads/growth/notes/workload.yaml"].clone();
    Some((draft, String::from_utf8(file).unwrap()))
}

/// An image that cannot be read: no draft, one comment that says why, and
/// the draft by itself once the image is read.
#[tokio::test]
async fn an_image_that_cannot_be_read_waits_and_is_drafted_once_it_can() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let alice = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let file = dir.path().join("read.json");
    let (mut keeper, reads) = reading(host, &file);
    for _ in 0..3 {
        keeper.tick().await;
    }
    assert_eq!(*reads.asked.lock().unwrap(), 3, "tried again by itself");
    let before = said(&keeper, &alice).await;
    assert!(drafted(&before).is_none(), "{before:#?}");
    let why: Vec<&String> = before
        .iter()
        .filter(|b| b.contains("has not drafted `growth/notes` yet"))
        .collect();
    assert_eq!(why.len(), 1, "said once: {before:#?}");
    assert!(
        why[0].contains("could not read the image") && why[0].contains("Not authorized"),
        "{why:?}"
    );
    assert!(
        !before.iter().any(|b| tenir_githost::drafted::is_card(b)),
        "what a registry says is no mark of Tenir's: {before:#?}"
    );
    let view = keeper.last_views().unwrap().workloads;
    let notes = view.iter().find(|w| w.workload == "growth/notes").unwrap();
    assert!(notes.because.contains("tries again"), "{notes:?}");

    // Not on every tick, unless told.
    keeper.draft_again_after = std::time::Duration::from_secs(60);
    keeper.tick().await;
    keeper.tick().await;
    assert_eq!(*reads.asked.lock().unwrap(), 4);

    std::fs::write(&file, "{}").unwrap();
    let (keeper, _) = reading(keeper.host, &file);
    keeper.tick().await;
    let (_, text) = drafted(&said(&keeper, &alice).await).expect("the draft");
    assert!(text.contains("@sha256:cccc"), "{text}");
    keeper.tick().await;
    let cards = said(&keeper, &alice)
        .await
        .iter()
        .filter(|b| tenir_githost::drafted::is_card(b))
        .count();
    assert_eq!(cards, 1, "drafted once");
}

/// A card made without reading the image, as a keeper before this one made
/// it, is made again, and not over what a person changed since.
#[tokio::test]
async fn a_draft_without_a_digest_is_made_again_unless_the_files_changed() {
    for changed in [false, true] {
        let dir = TempDir::new().unwrap();
        let host = host(&dir);
        let alice = host
            .open_change_as(declaration("growth", "notes"), "alice")
            .unwrap();
        let file = dir.path().join("read.json");
        std::fs::write(&file, "{}").unwrap();
        let on = if changed {
            // The card was made from main, which holds no such file.
            host.head().await.unwrap()
        } else {
            host.change(&alice).await.unwrap().head
        };
        let path = "workloads/growth/notes/workload.yaml".to_owned();
        let old = "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes-agent:1.0\nrun: { finishWithin: 30m }\n";
        let section = tenir_githost::drafted::Draft {
            on,
            files: [(path, old.as_bytes().to_vec())].into(),
        }
        .section()
        .unwrap();
        host.comment_as(&alice, "tenir[bot]", &format!("Drafting.\n\n{DRAFTING}"))
            .unwrap();
        host.comment_as(&alice, "tenir[bot]", &section).unwrap();
        let (keeper, _) = reading(host, &file);
        keeper.tick().await;
        let (_, text) = drafted(&said(&keeper, &alice).await).expect("a card");
        assert_eq!(text.contains("@sha256:cccc"), !changed, "{text}");
    }
}

/// The keeper's credentials for the registry that must be there: it waits
/// for them before it does anything, then goes on without reading, and by
/// itself once they come.
#[tokio::test]
async fn the_keeper_waits_for_a_secret_that_comes_after_its_pod() {
    use std::time::{Duration, Instant};
    use tenir_keeper::sign_in::SignIn;
    use tenir_keeper::state::Status;
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let alice = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let file = dir.path().join("read.json");
    let (mut keeper, reads) = reading(host, &file);
    keeper.sign_in = Some(SignIn {
        file: file.clone(),
        secret: "acme-registry-read".into(),
        until: Instant::now() + Duration::from_secs(180),
    });
    let Status::AwaitingSignIn { why } = keeper.tick().await else {
        panic!("the keeper did not wait");
    };
    assert!(
        why.contains("read.json") && why.contains("the Secret acme-registry-read"),
        "{why}"
    );
    assert_eq!(*reads.asked.lock().unwrap(), 0, "nothing was read");
    assert!(said(&keeper, &alice).await.is_empty(), "nothing was done");

    // It never comes: past the wait the keeper goes on, drafts nothing and
    // says what is missing.
    keeper.sign_in.as_mut().unwrap().until = Instant::now();
    assert!(!matches!(
        keeper.tick().await,
        Status::AwaitingSignIn { .. }
    ));
    assert!(drafted(&said(&keeper, &alice).await).is_none());
    assert!(keeper.sign_in.as_ref().unwrap().missing().is_some());

    std::fs::write(&file, "{}").unwrap();
    keeper.tick().await;
    assert!(drafted(&said(&keeper, &alice).await).is_some());
    assert!(keeper.sign_in.as_ref().unwrap().missing().is_none());
}
