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

/// The digest the stand-in stage gives every image.
const STAGED_DIGEST: &str =
    "sha256:5555555555555555555555555555555555555555555555555555555555555555";

/// A stage that reads an agent's image as the notes sample's: port 80, the
/// volume /data, a health check that asks /healthz; and copies it into the
/// lab charter's registry. A task's declaration only moves on. While `ends`
/// holds what a stage ended with, it ends with that instead.
#[derive(Default)]
struct Stages {
    steps: std::sync::Mutex<Vec<(u64, bool)>>,
    ends: std::sync::Mutex<Option<tenir_keeper::draft::Found>>,
}

/// What the stand-in stage finds of `image`: the notes sample, staged.
fn staged_found(image: &str) -> tenir_keeper::draft::Found {
    tenir_keeper::draft::Found {
        inspection: Some(notes_inspection(image)),
        staged: Some(format!(
            "ghcr.io/acme/agents/helper:stage-5555555555555555@{STAGED_DIGEST}"
        )),
        ..Default::default()
    }
}

fn notes_inspection(reference: &str) -> tenir_oci::Inspection {
    serde_json::from_value(serde_json::json!({
        "reference": reference,
        "pinned": format!("ghcr.io/acme/helper@{STAGED_DIGEST}"),
        "digest": STAGED_DIGEST, "os": "linux", "architecture": "arm64",
        "entrypoint": ["/notes"], "layers": 1, "size": 1,
        "exposedPorts": ["80/tcp"], "volumes": ["/data"], "healthCheck": true, "healthPath": "/healthz",
    }))
    .unwrap()
}

impl tenir_keeper::trial::Trials for Stages {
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
            let agent = declaration.declared.workload_type.has_sessions();
            self.steps
                .lock()
                .unwrap()
                .push((declaration.change.number, agent));
            if !agent {
                return tenir_keeper::trial::Progress::Running;
            }
            let found = self
                .ends
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| staged_found(&declaration.image));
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

/// A declaration of an agent with what its owner wrote besides the image.
fn agent_declaration_with(team: &str, name: &str, more: &str) -> NewChange {
    let mut change = agent_declaration(team, name);
    let path = format!("workloads/{team}/{name}/workload.yaml");
    let mut text = String::from_utf8(change.files[&path].clone().unwrap()).unwrap();
    text.push_str(more);
    change.files.insert(path, Some(text.into_bytes()));
    change
}

/// A keeper on `host` whose stage is [`Stages`].
fn staging(host: LocalHost) -> (Keeper<LocalHost, GitDir>, std::sync::Arc<Stages>) {
    let source = GitDir(host.repository().to_owned());
    let stages = std::sync::Arc::new(Stages::default());
    let keeper = Keeper::new(
        Name::new("lab").unwrap(),
        host,
        source,
        Index::builtin().unwrap(),
    )
    .with_trials(stages.clone());
    (keeper, stages)
}

/// The draft of an agent: inspected and staged, never wrapped or run, with
/// the card that says what this release does and does not do; once, and
/// what its owner wrote stays theirs.
#[tokio::test]
async fn a_declared_agent_is_drafted_from_its_staged_image_and_inspection() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(
            agent_declaration_with(
                "growth",
                "helper",
                "serve:\n  callers: [\"pod:support/helpdesk\"]\n  answerWithin: 1m\n",
            ),
            "alice",
        )
        .unwrap();
    let notes = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let (keeper, stages) = staging(host);
    for _ in 0..3 {
        keeper.tick().await;
    }
    // The task's draft moves on every tick; the agent is staged once and
    // drafted once.
    let steps = stages.steps.lock().unwrap().clone();
    assert_eq!(
        steps
            .iter()
            .filter(|(n, agent)| *n == helper.number && *agent)
            .count(),
        1,
        "{steps:?}"
    );
    assert_eq!(
        steps.iter().filter(|(n, _)| *n == notes.number).count(),
        3,
        "{steps:?}"
    );
    let said = said(&keeper, &helper).await;
    assert!(
        said[0].contains("Tenir is drafting the agent `growth/helper`")
            && said[0]
                .contains("copies it into ghcr.io/acme/agents by its digest with nothing added")
            && said[0]
                .contains("tries it once where the trial needs nothing a person must approve")
            && said[0].contains(DRAFTING)
            && said[0].contains(tenir_keeper::declare::AGENT),
        "{}",
        said[0]
    );
    let cards: Vec<&String> = said
        .iter()
        .filter(|b| tenir_githost::drafted::is_card(b))
        .collect();
    assert_eq!(cards.len(), 1, "drafted once: {said:#?}");
    let card = cards[0];
    let draft = tenir_githost::drafted::Draft::read(card).expect("the drafted files");
    let text =
        String::from_utf8(draft.files["workloads/growth/helper/workload.yaml"].clone()).unwrap();
    let workload: tenir_record::workload::Workload = tenir_record::parse::from_yaml(&text).unwrap();
    // The staged image, by its digest, in the charter's registry.
    assert_eq!(
        workload.image.as_ref().unwrap().to_string(),
        format!("ghcr.io/acme/agents/helper:stage-5555555555555555@{STAGED_DIGEST}")
    );
    let serve = workload.serve.clone().unwrap();
    assert_eq!(
        serve.ready.unwrap().to_string(),
        "/healthz",
        "from the health check"
    );
    assert_eq!(
        workload
            .kept_files()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["/data"],
        "from the image's volume"
    );
    assert_eq!(serve.resume_within.unwrap().to_string(), "8s", "proposed");
    // What alice wrote stays hers.
    assert_eq!(serve.answer_within.unwrap().to_string(), "1m");
    assert_eq!(
        serve
            .callers
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["pod:support/helpdesk"]
    );
    // The charter's draft allocation for each session; growth's 4 CPU and
    // 8Gi, less release-notes' share, hold that many.
    let allocation = workload.allocation.clone().unwrap();
    assert_eq!(
        (allocation.cpu.as_str(), allocation.memory.as_str()),
        ("1", "2Gi")
    );
    assert!(
        text.starts_with("# Drafted by Tenir from its inspection of the image, with no trial run."),
        "{text}"
    );
    for line in [
        "helper · proposed",
        "Serves:          ghcr.io/acme/agents/helper:stage-5555555555555555@sha256:5555",
        "Staged:          ghcr.io/acme/helper:1.0 copied into ghcr.io/acme/agents by its digest, nothing added",
        "Read from image: it exposes port 80 · its health check asks /healthz, which becomes serve.ready · it declares the volume /data, which each session keeps",
        "Called by:       pods of support/helpdesk · nobody else",
        "Keeps true:      each answer within 1m, or the door ends it",
        "Proposed:        resumeWithin 8s, the longest Tenir allows · 1 CPU and 2Gi for each running session, the charter's draft allocation",
        "Still to prove:  that the image serves: no trial run yet, it has not run · no scenario yet · the resume time of 8s: not measured",
        "Not covered:     the quality of answers · token spend · work that goes on after an answer · retiring, which is not built",
        "Runs on:         Agent Substrate actors · gVisor · Tenir's door",
        "Asks you first:  a new model, tool, host, agent or caller",
        "Staged:          ghcr.io/acme/helper:1.0 copied into ghcr.io/acme/agents by its digest, nothing added\n                 for linux/arm64 alone: nodes of another architecture cannot run it",
        "Accept it with `tenir accept growth/helper`",
    ] {
        assert!(card.contains(line), "{line}\n{card}");
    }
    assert!(!card.contains("Measured:"), "nothing was measured: {card}");
    // The console's rows of the card read every line.
    let rows = tenir_keeper::draft::card_lines(card);
    assert!(rows.iter().any(|r| r.label == "Staged"), "{rows:?}");
    // Its status names what it waits for.
    let view = keeper.last_views().unwrap().workloads;
    let helper_view = view.iter().find(|w| w.workload == "growth/helper").unwrap();
    assert!(
        helper_view.because.contains("Tenir drafted the agent in #")
            && helper_view
                .because
                .contains("it waits for its team to accept the draft"),
        "{helper_view:?}"
    );
}

/// An image that says nothing of serving: the draft is still made, and the
/// card says in plain words what to do before accepting.
#[tokio::test]
async fn an_agent_whose_image_exposes_no_port_80_and_asks_no_path_is_drafted_with_what_to_do() {
    let found = tenir_keeper::draft::Found {
        inspection: Some(
            serde_json::from_value(serde_json::json!({
                "reference": "ghcr.io/acme/helper:1.0",
                "pinned": format!("ghcr.io/acme/helper@{STAGED_DIGEST}"),
                "digest": STAGED_DIGEST, "os": "linux", "architecture": "arm64",
                "entrypoint": ["/helper"], "layers": 1, "size": 1,
                "exposedPorts": ["8080/tcp"],
            }))
            .unwrap(),
        ),
        staged: None,
        ..Default::default()
    };
    let charter = charter(&host(&TempDir::new().unwrap())).await;
    let declared: tenir_record::workload::Workload = tenir_record::parse::from_yaml(
        "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/helper:1.0\n",
    )
    .unwrap();
    let agent = tenir_keeper::draft::complete_agent(&declared, &found, &charter, &[]);
    // Unstaged, it is pinned where its owner keeps it, as a task's is.
    assert_eq!(
        agent.completed.image.as_ref().unwrap().to_string(),
        format!("ghcr.io/acme/helper@{STAGED_DIGEST}")
    );
    assert!(agent.completed.serve.as_ref().unwrap().ready.is_none());
    assert!(agent.completed.kept_files().is_empty());
    let all = agent.warnings.join("\n");
    for words in [
        "The image exposes `8080/tcp`, not port 80",
        "Make it listen on `$PORT`, or on port 80",
        "The image has no health check, so the draft names no ready path. Write serve.ready yourself before you accept",
        "Name its callers under serve.callers before you accept",
    ] {
        assert!(all.contains(words), "{words}\n{all}");
    }
    // 4 sessions of 1 CPU and 2Gi fill growth's 4 CPU and 8Gi.
    assert_eq!(agent.completed.allocation.unwrap().at_once, 4);
}

/// A health check over TLS warns whatever its port, `https://localhost:80`
/// too; a plain one on port 80 does not.
#[tokio::test]
async fn an_agent_s_health_check_over_tls_always_warns() {
    let charter = charter(&host(&TempDir::new().unwrap())).await;
    let declared: tenir_record::workload::Workload = tenir_record::parse::from_yaml(
        "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/helper:1.0\n",
    )
    .unwrap();
    for tls in [true, false] {
        let mut inspection = notes_inspection("ghcr.io/acme/helper:1.0");
        inspection.health_check = true;
        inspection.health_path = Some("/healthz".into());
        inspection.health_port = Some(80);
        inspection.health_tls = tls;
        let found = tenir_keeper::draft::Found {
            inspection: Some(inspection),
            ..Default::default()
        };
        let agent = tenir_keeper::draft::complete_agent(&declared, &found, &charter, &[]);
        let all = agent.warnings.join("\n");
        assert_eq!(all.contains("asks over TLS"), tls, "{all}");
    }
}

/// A health check in a form whose meaning Tenir does not know gives no
/// ready path, and the card says so: it never states a guess as a reading.
#[tokio::test]
async fn an_agent_s_health_check_that_names_no_http_address_gives_no_ready_path() {
    let charter = charter(&host(&TempDir::new().unwrap())).await;
    let declared: tenir_record::workload::Workload = tenir_record::parse::from_yaml(
        "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/helper:1.0\n",
    )
    .unwrap();
    let mut inspection = notes_inspection("ghcr.io/acme/helper:1.0");
    inspection.health_check = true;
    inspection.health_path = None;
    let found = tenir_keeper::draft::Found {
        inspection: Some(inspection),
        ..Default::default()
    };
    let agent = tenir_keeper::draft::complete_agent(&declared, &found, &charter, &[]);
    assert!(agent.completed.serve.as_ref().unwrap().ready.is_none());
    assert!(
        !agent.read.iter().any(|r| r.contains("health check")),
        "{:?}",
        agent.read
    );
    let all = agent.warnings.join("\n");
    assert!(
        all.contains("The image's health check gives no path")
            && all.contains("Write serve.ready yourself before you accept"),
        "{all}"
    );
}

/// What the owner wrote is never overridden, the image's digest aside: the
/// staged image carries the owner's digest from the charter's registry.
#[tokio::test]
async fn what_the_owner_wrote_of_an_agent_stays() {
    let charter = charter(&host(&TempDir::new().unwrap())).await;
    let declared: tenir_record::workload::Workload = tenir_record::parse::from_yaml(
        "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/helper:1.0\nserve: { ready: /live, resumeWithin: 3s, callers: [growth/notes] }\nkeep: { files: [/state], saveEvery: 30m }\nallocation: { cpu: 500m, memory: 512Mi, atOnce: 2 }\n",
    )
    .unwrap();
    let found = tenir_keeper::draft::Found {
        inspection: Some(notes_inspection("ghcr.io/acme/helper:1.0")),
        staged: Some(format!(
            "ghcr.io/acme/agents/helper:stage-5@{STAGED_DIGEST}"
        )),
        ..Default::default()
    };
    let agent = tenir_keeper::draft::complete_agent(&declared, &found, &charter, &[]);
    let mut expected = declared.clone();
    expected.image = Some(
        tenir_record::values::ImageRef::parse(&format!(
            "ghcr.io/acme/agents/helper:stage-5@{STAGED_DIGEST}"
        ))
        .unwrap(),
    );
    assert_eq!(agent.completed, expected);
    assert!(agent.proposed.is_empty(), "{:?}", agent.proposed);
    assert!(agent.warnings.is_empty(), "{:?}", agent.warnings);
}

/// A declaration of an agent that a keeper before this one answered with
/// "not drafted yet" is drafted now.
#[tokio::test]
async fn an_agent_an_older_keeper_did_not_draft_is_drafted_now() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(agent_declaration("growth", "helper"), "alice")
        .unwrap();
    host.comment_as(
        &helper,
        "tenir[bot]",
        &format!(
            "`growth/helper` is an agent, and Tenir does not draft agents yet.\n\n{}",
            tenir_keeper::declare::AGENT
        ),
    )
    .unwrap();
    let (keeper, stages) = staging(host);
    keeper.tick().await;
    assert_eq!(*stages.steps.lock().unwrap(), [(helper.number, true)]);
    let said = said(&keeper, &helper).await;
    assert!(
        said.iter().any(|b| tenir_githost::drafted::is_card(b)),
        "{said:#?}"
    );
}

/// Each way a stage ends without the image read or staged, as the cluster's
/// stage ends it: no charter, no Jobs, no nodes, a stage that cannot start,
/// the nodes unread where the charter names no registry, and an image read
/// but not staged where it names one. Over several ticks the keeper says
/// why once and drafts nothing; once the cause has passed, the draft comes.
#[tokio::test]
async fn an_agent_whose_image_was_not_read_or_staged_gets_no_draft_until_it_is() {
    use tenir_keeper::draft::Found;
    let notes = |notes: &[&str]| Found {
        notes: notes.iter().map(|n| (*n).to_owned()).collect(),
        ..Found::default()
    };
    let paths = [
        notes(&["The cluster has no charter."]),
        notes(&["Tenir could not read its Jobs: jobs.batch is forbidden."]),
        notes(&["Tenir could not read the cluster's nodes: nodes is forbidden."]),
        notes(&["Tenir could not start the stage: jobs.batch is forbidden."]),
        notes(&[
            tenir_keeper::trial::NO_REGISTRY_FOR_AGENTS,
            "Tenir could not read the cluster's nodes: nodes is forbidden.",
        ]),
        Found {
            staged: None,
            ..staged_found("ghcr.io/acme/helper:1.0")
        },
    ];
    for (i, ends) in paths.into_iter().enumerate() {
        let dir = TempDir::new().unwrap();
        let host = host(&dir);
        let helper = host
            .open_change_as(agent_declaration("growth", "helper"), "alice")
            .unwrap();
        let (mut keeper, stages) = staging(host);
        keeper.draft_again_after = std::time::Duration::ZERO;
        let why = ends
            .notes
            .last()
            .cloned()
            .unwrap_or_else(|| "has not staged the image into ghcr.io/acme/agents".into());
        *stages.ends.lock().unwrap() = Some(ends);
        for _ in 0..4 {
            keeper.tick().await;
        }
        let tries = stages.steps.lock().unwrap().len();
        assert_eq!(tries, 4, "path {i}: tried again by itself");
        let before = said(&keeper, &helper).await;
        assert!(
            !before.iter().any(|b| tenir_githost::drafted::is_card(b)),
            "path {i}: no draft: {before:#?}"
        );
        let held: Vec<&String> = before
            .iter()
            .filter(|b| b.contains("Tenir has not drafted `growth/helper` yet"))
            .collect();
        assert_eq!(held.len(), 1, "path {i}: said once: {before:#?}");
        assert!(held[0].contains(&why), "path {i}: {why}\n{}", held[0]);
        assert!(
            !held[0].contains("not staged: the charter names no registry"),
            "path {i}: {}",
            held[0]
        );
        // The cause passes: the draft comes, once.
        *stages.ends.lock().unwrap() = None;
        keeper.tick().await;
        keeper.tick().await;
        let after = said(&keeper, &helper).await;
        let cards: Vec<&String> = after
            .iter()
            .filter(|b| tenir_githost::drafted::is_card(b))
            .collect();
        assert_eq!(cards.len(), 1, "path {i}: drafted once: {after:#?}");
        assert!(
            cards[0].contains(&format!("@{STAGED_DIGEST}"))
                && cards[0].contains("copied into ghcr.io/acme/agents by its digest"),
            "path {i}: {}",
            cards[0]
        );
    }
}

/// Every draft the keeper writes from an image's volumes reads back and
/// passes the gate's rule for kept directories: of nested volumes the
/// outermost, of the same directory written two ways one, and at most the
/// gate's limit, each left out said on the card.
#[tokio::test]
async fn an_agent_s_drafted_kept_directories_pass_the_record_and_the_gate() {
    let many: Vec<String> = (0..40).map(|n| format!("/v{n:02}")).collect();
    let cases: Vec<(Vec<String>, Vec<&str>, &str)> = vec![
        (
            vec!["/data".into(), "/data/cache".into()],
            vec!["/data"],
            "The draft leaves out /data/cache (inside /data)",
        ),
        (
            vec!["/data/cache".into(), "/data/".into(), "/data".into()],
            vec!["/data"],
            "The image declares /data more than once",
        ),
        (
            many.clone(),
            many[..31].iter().map(String::as_str).collect(),
            "The image declares 40 directories a session could keep, and an agent keeps at most 31",
        ),
        (
            vec!["relative".into(), "/run/ate/x".into(), "/state".into()],
            vec!["/state"],
            "which a session cannot keep",
        ),
    ];
    for (volumes, kept, said_why) in cases {
        let dir = TempDir::new().unwrap();
        let host = host(&dir);
        let helper = host
            .open_change_as(agent_declaration("growth", "helper"), "alice")
            .unwrap();
        let (keeper, stages) = staging(host);
        let mut found = staged_found("ghcr.io/acme/helper:1.0");
        found.inspection.as_mut().unwrap().volumes = volumes.clone();
        *stages.ends.lock().unwrap() = Some(found);
        keeper.tick().await;
        let said = said(&keeper, &helper).await;
        let card = said
            .iter()
            .find(|b| tenir_githost::drafted::is_card(b))
            .unwrap_or_else(|| panic!("{volumes:?}: no card: {said:#?}"));
        let draft = tenir_githost::drafted::Draft::read(card).unwrap();
        let text = String::from_utf8(draft.files["workloads/growth/helper/workload.yaml"].clone())
            .unwrap();
        let workload: tenir_record::workload::Workload = tenir_record::parse::from_yaml(&text)
            .unwrap_or_else(|e| panic!("{volumes:?}: the draft does not read: {e:?}\n{text}"));
        let files: Vec<String> = workload
            .kept_files()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(files, kept, "{volumes:?}");
        assert!(
            files.len() <= tenir_record::agent::template::KEPT_DIRS_MAX,
            "{volumes:?}"
        );
        // The gate's dry run on the card names no refusal of the kept
        // directories (the lab charter refuses agents for another reason).
        assert!(
            !card.contains("keep.files has") && !card.contains("lie one inside the other"),
            "{volumes:?}: {card}"
        );
        assert!(card.contains(said_why), "{volumes:?}: {said_why}\n{card}");
    }
}

/// What an image's config says is shown, never rendered or read as one of
/// Tenir's marks: a volume named like the refusal mark leaves the
/// declaration drafted and not refused, and no link, mention or line of an
/// image's port or volume reaches the card as it came.
#[tokio::test]
async fn an_agent_s_image_values_reach_the_card_escaped() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(agent_declaration("growth", "helper"), "alice")
        .unwrap();
    let charter = charter(&host).await;
    let (keeper, stages) = staging(host);
    let mut found = staged_found("ghcr.io/acme/helper:1.0");
    let inspection = found.inspection.as_mut().unwrap();
    inspection.volumes = vec![
        REFUSED.to_owned(),
        "/x\n\n@octocat [click](https://example.com) ![i](https://example.com/i.png)".to_owned(),
        "/data".to_owned(),
    ];
    inspection.exposed_ports = vec![format!("8080/tcp`\n{DRAFTING}")];
    *stages.ends.lock().unwrap() = Some(found);
    keeper.tick().await;
    keeper.tick().await;
    let comments = keeper.host.comments(&helper).await.unwrap();
    assert!(
        !tenir_keeper::declare::marked(&comments, &charter, REFUSED),
        "{comments:#?}"
    );
    let said = said(&keeper, &helper).await;
    let cards: Vec<&String> = said
        .iter()
        .filter(|b| tenir_githost::drafted::is_card(b))
        .collect();
    assert_eq!(cards.len(), 1, "drafted, once: {said:#?}");
    let card = cards[0];
    for raw in [REFUSED, "\n@octocat", "8080/tcp`", "/x\n"] {
        assert!(!card.contains(raw), "{raw:?} in\n{card}");
    }
    for shown in [
        "`<! -- tenir:declaration refused -- >`",
        "`/x??@octocat [click](https://example.com) ![i](https://example.com/i.png)`",
        "`8080/tcp'?<! -- tenir:declaration drafting -- >`",
    ] {
        assert!(card.contains(shown), "{shown}\n{card}");
    }
}

/// An image with thousands of volumes and ports gives a bounded card: the
/// keeper takes at most 64 of each, the draft keeps at most 31, and the
/// card says what each bound cut.
#[tokio::test]
async fn an_agent_s_image_with_thousands_of_volumes_gives_a_bounded_card() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(agent_declaration("growth", "helper"), "alice")
        .unwrap();
    let (keeper, stages) = staging(host);
    let mut found = staged_found("ghcr.io/acme/helper:1.0");
    let inspection = found.inspection.as_mut().unwrap();
    inspection.volumes = (0..5000).map(|n| format!("/v{n:04}")).collect();
    inspection.exposed_ports = (0..3000).map(|n| format!("{}/tcp", 1000 + n)).collect();
    *stages.ends.lock().unwrap() = Some(found);
    keeper.tick().await;
    let said = said(&keeper, &helper).await;
    let card = said
        .iter()
        .find(|b| tenir_githost::drafted::is_card(b))
        .unwrap_or_else(|| panic!("no card: {said:#?}"));
    assert!(card.chars().count() < 16_000, "{} characters", card.len());
    for words in [
        "The image lists 5000 volumes, and Tenir takes at most 64: it took the first 64 by name.",
        "The image lists 3000 exposed ports, and Tenir takes at most 64: it took the first 64 by name.",
        "The image declares 64 directories a session could keep, and an agent keeps at most 31",
    ] {
        assert!(card.contains(words), "{words}\n{card}");
    }
    let draft = tenir_githost::drafted::Draft::read(card).unwrap();
    let text =
        String::from_utf8(draft.files["workloads/growth/helper/workload.yaml"].clone()).unwrap();
    let workload: tenir_record::workload::Workload = tenir_record::parse::from_yaml(&text).unwrap();
    assert_eq!(workload.kept_files().len(), 31);
}

/// A card that the host refuses holds that one declaration, and the next
/// declaration in the same tick is drafted; once the host takes comments
/// again, the held one is drafted too.
#[tokio::test]
async fn an_agent_s_refused_card_holds_that_declaration_alone() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(agent_declaration("growth", "helper"), "alice")
        .unwrap();
    let scribe = host
        .open_change_as(agent_declaration("growth", "scribe"), "alice")
        .unwrap();
    // Both were picked up: Tenir's marks are on them.
    for change in [&helper, &scribe] {
        host.comment_as(
            change,
            "tenir[bot]",
            &format!(
                "Tenir is drafting.\n\n{DRAFTING}\n{}",
                tenir_keeper::declare::AGENT
            ),
        )
        .unwrap();
    }
    host.refuse_comments(&helper, true);
    let (mut keeper, _) = staging(host);
    keeper.draft_again_after = std::time::Duration::ZERO;
    keeper.tick().await;
    let cards = |said: &[String]| {
        said.iter()
            .filter(|b| tenir_githost::drafted::is_card(b))
            .count()
    };
    assert_eq!(cards(&said(&keeper, &helper).await), 0);
    assert_eq!(
        cards(&said(&keeper, &scribe).await),
        1,
        "drafted in the same tick"
    );
    keeper.host.refuse_comments(&helper, false);
    keeper.tick().await;
    assert_eq!(
        cards(&said(&keeper, &helper).await),
        1,
        "drafted once it can"
    );
    assert_eq!(cards(&said(&keeper, &scribe).await), 1, "once");
}

/// Where no session fits in the team's allocation next to its other
/// workloads, the card says so and that 1 is proposed; where the team has
/// no allocation, it says that.
#[tokio::test]
async fn an_agent_s_card_says_when_no_session_fits() {
    let charter = charter(&host(&TempDir::new().unwrap())).await;
    let found = staged_found("ghcr.io/acme/helper:1.0");
    let declared = |team: &str| -> tenir_record::workload::Workload {
        tenir_record::parse::from_yaml(&format!(
            "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: {team}\nimage: ghcr.io/acme/helper:1.0\n"
        ))
        .unwrap()
    };
    let full: tenir_record::workload::Workload = tenir_record::parse::from_yaml(
        "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: ghcr.io/acme/other@sha256:5555555555555555555555555555555555555555555555555555555555555555\nserve: { ready: /r, callers: [growth/notes] }\nallocation: { cpu: '4', memory: 8Gi, atOnce: 1 }\n",
    )
    .unwrap();
    let agent =
        tenir_keeper::draft::complete_agent(&declared("growth"), &found, &charter, &[&full]);
    assert_eq!(agent.completed.allocation.as_ref().unwrap().at_once, 1);
    assert!(
        agent.proposed.iter().any(|p| p
            == "1 running at once: none fits in growth's allocation next to its other workloads, so 1 is proposed and the gate asks ops for the room"),
        "{:?}",
        agent.proposed
    );
    let agent = tenir_keeper::draft::complete_agent(&declared("growth"), &found, &charter, &[]);
    assert!(
        agent
            .proposed
            .iter()
            .any(|p| p.starts_with("4 running at once, what growth's allocation holds")),
        "{:?}",
        agent.proposed
    );
}

/// What the stage Job reports is checked: a staged image outside the
/// charter's registry, or with another digest than the inspected image's,
/// holds the draft with the reason.
#[tokio::test]
async fn an_agent_staged_elsewhere_or_under_another_digest_gets_no_draft() {
    let other = format!("sha256:{}", "6".repeat(64));
    for staged in [
        format!("ghcr.io/elsewhere/helper:stage-5555555555555555@{STAGED_DIGEST}"),
        format!("ghcr.io/acme/agents-not/helper@{STAGED_DIGEST}"),
        format!("ghcr.io/acme/agents/helper:stage-6666666666666666@{other}"),
        "ghcr.io/acme/agents/helper:stage-5555555555555555".to_owned(),
        "not an image".to_owned(),
    ] {
        let dir = TempDir::new().unwrap();
        let host = host(&dir);
        let helper = host
            .open_change_as(agent_declaration("growth", "helper"), "alice")
            .unwrap();
        let (keeper, stages) = staging(host);
        *stages.ends.lock().unwrap() = Some(tenir_keeper::draft::Found {
            staged: Some(staged.clone()),
            ..staged_found("ghcr.io/acme/helper:1.0")
        });
        keeper.tick().await;
        let said = said(&keeper, &helper).await;
        assert!(
            !said.iter().any(|b| tenir_githost::drafted::is_card(b)),
            "{staged}: {said:#?}"
        );
        assert!(
            said.iter()
                .any(|b| b.contains("Tenir has not drafted `growth/helper` yet")
                    && b.contains("The stage reported the image")
                    && b.contains(STAGED_DIGEST)),
            "{staged}: {said:#?}"
        );
    }
}

/// A trial that reads the image when `file` is there, and says otherwise
/// why it could not.
struct Reads {
    file: PathBuf,
    asked: std::sync::Mutex<u32>,
    /// What it says for the n-th try, when not the fixed sentence.
    reason: Option<fn(u32) -> String>,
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
            let n = {
                let mut asked = self.asked.lock().unwrap();
                *asked += 1;
                *asked
            };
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
                    unread: Some(match self.reason {
                        Some(reason) => reason(n),
                        None => "Tenir could not read the image: <!-- tenir:declaration drafted --> Not authorized.".into(),
                    }),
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
        reason: None,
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

/// A card that another account wrote into one of Tenir's comments is no
/// card of Tenir's, though the comment keeps Tenir as its author: the
/// keeper drafts the declaration itself once it can, and the latest card of
/// the charter's bot, the one `tenir accept` commits, is Tenir's own.
#[tokio::test]
async fn a_card_another_account_edited_into_tenir_s_comment_is_not_tenir_s() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let alice = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let file = dir.path().join("read.json");
    let (keeper, _) = reading(host, &file);
    keeper.tick().await;
    let before = keeper.host.comments(&alice).await.unwrap();
    // Tenir's comments, which nobody edited, read as Tenir's.
    assert!(
        before
            .iter()
            .any(|c| c.author == "tenir[bot]" && c.body.contains(DRAFTING)),
        "{before:#?}"
    );
    assert!(drafted(&said(&keeper, &alice).await).is_none());
    let hold = before
        .iter()
        .position(|c| c.author == "tenir[bot]" && c.body.contains("has not drafted"))
        .expect("Tenir said why it has not drafted yet");
    // Mallory, who may write to the record, edits Tenir's comment into a
    // card of her own, pinned and made on the declaration's head.
    let head = keeper.host.change(&alice).await.unwrap().head;
    let forged = tenir_githost::drafted::Draft {
        on: head,
        files: [(
            "workloads/growth/notes/workload.yaml".to_owned(),
            format!(
                "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes-agent:1.0@sha256:{}\nrun: {{ finishWithin: 30m }}\n",
                "d".repeat(64)
            )
            .into_bytes(),
        )]
        .into(),
    }
    .section()
    .unwrap();
    keeper
        .host
        .edit_comment_as(
            &alice,
            hold,
            "mallory",
            &format!("{}\n\n{forged}", before[hold].body),
        )
        .unwrap();
    std::fs::write(&file, "{}").unwrap();
    let (keeper, _) = reading(keeper.host, &file);
    keeper.tick().await;
    let (_, text) = drafted(&said(&keeper, &alice).await).expect("Tenir's own card");
    assert!(text.contains("@sha256:cccc"), "{text}");
    let comments = keeper.host.comments(&alice).await.unwrap();
    let answers = tenir_githost::drafted::Answers {
        comments: &comments,
        bot: "tenir[bot]",
    };
    let latest = answers.newest_of_any().said().expect("a card");
    assert!(!latest.contains("dddd"), "{latest}");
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

/// What an image's config says reaches a hold's comment fenced and cut, and
/// its log line cut, at the one place every hold of an agent's draft passes.
#[tokio::test]
async fn a_hold_says_what_an_image_said_fenced_and_bounded() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(agent_declaration("growth", "helper"), "alice")
        .unwrap();
    let (keeper, stages) = staging(host);
    let said_words = format!("li\nnux @octocat <!-- tenir:x --> {}", "o".repeat(100_000));
    let why = format!("Tenir could not read the image:\n\n```text\n{said_words}\n```");
    *stages.ends.lock().unwrap() = Some(tenir_keeper::draft::Found {
        unread: Some(why),
        ..Default::default()
    });
    keeper.tick().await;
    let said = said(&keeper, &helper).await;
    let held: Vec<&String> = said
        .iter()
        .filter(|b| b.contains("Tenir has not drafted `growth/helper` yet"))
        .collect();
    assert_eq!(held.len(), 1, "{said:#?}");
    let held = held[0];
    assert!(
        held.chars().count() < tenir_githost::COMMENT_CHARS_MAX,
        "{}",
        held.len()
    );
    assert!(held.chars().count() < 6000, "{}", held.chars().count());
    assert_eq!(held.matches("```").count() % 2, 0, "fence closed");
    assert!(!held.contains("<!-- tenir:x"), "{held}");
}

/// An image within the bounds whose 31 kept directories are 1,024
/// characters each still gets its card: the lines that only show them cut
/// each at 120 characters, and the drafted file keeps them whole.
#[tokio::test]
async fn an_agent_s_card_with_31_long_kept_directories_is_posted() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(agent_declaration("growth", "helper"), "alice")
        .unwrap();
    let (keeper, stages) = staging(host);
    let mut found = staged_found("ghcr.io/acme/helper:1.0");
    let long: Vec<String> = (0..31)
        .map(|n| format!("/{n:02}{}", "d".repeat(1021)))
        .collect();
    found.inspection.as_mut().unwrap().volumes = long.clone();
    *stages.ends.lock().unwrap() = Some(found);
    keeper.tick().await;
    let said = said(&keeper, &helper).await;
    let card = said
        .iter()
        .find(|b| tenir_githost::drafted::is_card(b))
        .unwrap_or_else(|| {
            panic!(
                "no card: {:#?}",
                said.iter()
                    .map(|b| b.chars().take(300).collect::<String>())
                    .collect::<Vec<_>>()
            )
        });
    assert!(card.chars().count() <= tenir_githost::COMMENT_CHARS_MAX);
    assert!(
        !card.contains(&long[0]) || card.matches(&long[0]).count() == 1,
        "only the file holds it whole"
    );
    let draft = tenir_githost::drafted::Draft::read(card).unwrap();
    let text =
        String::from_utf8(draft.files["workloads/growth/helper/workload.yaml"].clone()).unwrap();
    let workload: tenir_record::workload::Workload = tenir_record::parse::from_yaml(&text).unwrap();
    assert_eq!(workload.kept_files().len(), 31);
}

/// A hold is said once for each head and reason: the same reason on the
/// same head is not said again, a new one is, and the closing sentence is
/// true of each.
#[tokio::test]
async fn a_hold_is_said_once_for_each_head_and_reason() {
    use tenir_keeper::draft::Found;
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let helper = host
        .open_change_as(agent_declaration("growth", "helper"), "alice")
        .unwrap();
    let (mut keeper, stages) = staging(host);
    keeper.draft_again_after = std::time::Duration::ZERO;
    let ends = |why: &str| {
        *stages.ends.lock().unwrap() = Some(Found {
            notes: vec![why.to_owned()],
            ..Found::default()
        });
    };
    let holds = |said: &[String]| {
        said.iter()
            .filter(|b| b.contains("Tenir has not drafted `growth/helper` yet"))
            .cloned()
            .collect::<Vec<_>>()
    };
    ends("Tenir could not read its Jobs: jobs.batch is forbidden.");
    keeper.tick().await;
    keeper.tick().await;
    assert_eq!(holds(&said(&keeper, &helper).await).len(), 1);
    ends("The stage reported another digest.");
    keeper.tick().await;
    keeper.tick().await;
    let held = holds(&said(&keeper, &helper).await);
    assert_eq!(held.len(), 2, "{held:#?}");
    assert!(held[1].contains("The stage reported another digest."));
    assert!(
        held.iter()
            .all(|h| !h.contains("until it has read the image")),
        "{held:#?}"
    );
}

/// The card's line about one architecture is printed when it is true: the
/// image was staged, or the draft names the inspected manifest; an image
/// declared by an index digest and not staged keeps the whole index.
#[tokio::test]
async fn the_card_says_one_architecture_only_when_that_is_what_the_draft_names() {
    let charter = charter(&host(&TempDir::new().unwrap())).await;
    let index = format!("sha256:{}", "7".repeat(64));
    let line = "for linux/arm64 alone";
    let card_for = |image: &str, staged: bool| {
        let declared: tenir_record::workload::Workload = tenir_record::parse::from_yaml(&format!(
            "kind: Workload\nversion: v1alpha1\ntype: agent\nteam: growth\nimage: {image}\n"
        ))
        .unwrap();
        let mut found = staged_found("ghcr.io/acme/helper:1.0");
        if !staged {
            found.staged = None;
        }
        let agent = tenir_keeper::draft::complete_agent(&declared, &found, &charter, &[]);
        let workload = tenir_record::values::WorkloadRef::parse("growth/helper").unwrap();
        let drafted = tenir_githost::drafted::Draft {
            on: tenir_githost::Revision("0".repeat(40)),
            files: Default::default(),
        };
        tenir_keeper::draft::agent_card(
            &tenir_keeper::draft::Card {
                workload: &workload,
                completed: &agent.completed,
                found: &found,
                charter: &charter,
                needs_ops: &[],
                calls: &[],
                scenarios: &[],
                words: None,
                drafted: &drafted,
            },
            &agent,
            &declared,
        )
    };
    let by_tag = card_for("ghcr.io/acme/helper:1.0", true);
    assert!(by_tag.contains(line), "{by_tag}");
    let by_index = card_for(&format!("ghcr.io/acme/helper@{index}"), false);
    assert!(!by_index.contains(line), "{by_index}");
    let by_manifest = card_for(&format!("ghcr.io/acme/helper@{STAGED_DIGEST}"), false);
    assert!(by_manifest.contains(line), "{by_manifest}");
}

/// A reading with `reason` for its n-th try, tried every tick.
fn reading_with(
    host: LocalHost,
    file: &Path,
    reason: fn(u32) -> String,
) -> (Keeper<LocalHost, GitDir>, std::sync::Arc<Reads>) {
    let source = GitDir(host.repository().to_owned());
    let reads = std::sync::Arc::new(Reads {
        file: file.to_owned(),
        asked: std::sync::Mutex::new(0),
        reason: Some(reason),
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

fn holds(said: &[String]) -> Vec<&String> {
    said.iter()
        .filter(|b| b.contains("has not drafted `growth/notes` yet"))
        .collect()
}

/// A reason whose letters change on every try (a digest in letters) is
/// said three times on a head, the last time with the promise of silence,
/// and then only logged; a new head starts the count again.
#[tokio::test]
async fn a_reason_that_changes_each_try_is_said_at_most_three_times_for_a_head() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let alice = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let file = dir.path().join("read.json");
    let (keeper, reads) = reading_with(host, &file, |n| {
        let letters: String = n
            .to_string()
            .chars()
            .map(|c| char::from(b'a' + c.to_digit(10).unwrap() as u8))
            .collect();
        format!("Tenir could not read the image: registry answered {letters}x{letters}")
    });
    for _ in 0..12 {
        keeper.tick().await;
    }
    assert_eq!(*reads.asked.lock().unwrap(), 12);
    let said_now = said(&keeper, &alice).await;
    let held = holds(&said_now);
    assert_eq!(held.len(), 3, "{said_now:#?}");
    assert!(held[2].contains("last comment on this head"), "{held:?}");
    assert!(!held[1].contains("last comment on this head"), "{held:?}");

    let before_head = keeper.host.change(&alice).await.unwrap().head;
    keeper
        .host
        .push_to_change_as(
            &alice,
            [(
                "workloads/growth/notes/workload.yaml".to_owned(),
                Some(b"kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: ghcr.io/acme/notes-agent:1.1\n".to_vec()),
            )]
            .into(),
            "alice",
        )
        .unwrap();
    assert_ne!(keeper.host.change(&alice).await.unwrap().head, before_head);
    for _ in 0..12 {
        keeper.tick().await;
    }
    let said_now = said(&keeper, &alice).await;
    assert_eq!(
        holds(&said_now).len(),
        6,
        "a new head counts again: {said_now:#?}"
    );
}

/// Two reasons that stay the same on one head are each said once, however
/// many tries there are.
#[tokio::test]
async fn two_fixed_reasons_on_one_head_are_each_said_once() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let alice = host
        .open_change_as(declaration("growth", "notes"), "alice")
        .unwrap();
    let file = dir.path().join("read.json");
    let (keeper, _) = reading_with(host, &file, |n| {
        if n % 2 == 0 {
            "Tenir could not read the image: first fixed reason".into()
        } else {
            "Tenir could not read the image: second fixed reason".into()
        }
    });
    for _ in 0..10 {
        keeper.tick().await;
    }
    let said_now = said(&keeper, &alice).await;
    let held = holds(&said_now);
    assert_eq!(held.len(), 2, "{said_now:#?}");
    assert!(held.iter().all(|b| !b.contains("last comment")), "{held:?}");
}
