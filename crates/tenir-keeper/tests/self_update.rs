// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir moves itself: a keeper on this release finds the next one and
//! opens the move, whose first step only it renders; a keeper on the next
//! release then continues from the changelog entry. The gate judges each change with the packs of the
//! newer of the base's and the head's release.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use tempfile::TempDir;
use tenir_cluster::gitops::{AppRef, Applied, GitOpsEngine};
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate, GitHost};
use tenir_keeper::execute::Checker;
use tenir_keeper::plan::Inputs;
use tenir_keeper::self_update::{Release, Releases};
use tenir_keeper::{GitDir, Keeper, Status, now};
use tenir_packs::model::Step;
use tenir_packs::render::{ArgoCd, render};
use tenir_packs::{Index, Pack};
use tenir_record::changelog::{CheckRecord, CheckResult, Outcome};
use tenir_record::platform::{Component, Parameter};
use tenir_record::{Name, Snapshot};

/// Applies every revision; healthy unless told otherwise, as while a new
/// keeper's pod never becomes ready beside the old one.
struct Applies(std::sync::atomic::AtomicBool);

impl GitOpsEngine for Applies {
    async fn applied(&self, _: &AppRef, revision: &str) -> Result<Applied, tenir_cluster::Error> {
        let healthy = self.0.load(std::sync::atomic::Ordering::SeqCst);
        Ok(Applied {
            revision: Some(revision.to_owned()),
            synced: true,
            healthy,
            message: (!healthy)
                .then(|| "Deployment tenir-keeper: progress deadline exceeded".into()),
        })
    }
}

/// Passes every check, or fails the `keeper` check of the image step.
struct Checks {
    image_fails: bool,
}

impl Checker for Checks {
    async fn check(&self, _: &Name, _: &Component, _: &Pack, step: &Step) -> Vec<CheckRecord> {
        let failing = self.image_fails && step.id.as_str() == "image";
        vec![CheckRecord {
            name: "keeper".into(),
            result: if failing {
                CheckResult::Failed
            } else {
                CheckResult::Passed
            },
            at: now(),
            evidence: if failing {
                "the new keeper's pod is not ready".into()
            } else {
                "ready".into()
            },
        }]
    }
}

struct Out(Vec<Release>);

impl Releases for Out {
    fn list(&self) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, String>> + Send + '_>> {
        let listed = self.0.clone();
        Box::pin(async move { Ok(listed) })
    }
}

const OLD_IMAGE: &str = "ghcr.io/tenir-dev/tenir:0.4.0@sha256:1111111111111111111111111111111111111111111111111111111111111111";

/// The release after this one: its next minor version.
fn next() -> String {
    let mut parts = env!("CARGO_PKG_VERSION").split('.');
    let major: u64 = parts.next().unwrap().parse().unwrap();
    let minor: u64 = parts.next().unwrap().parse().unwrap();
    format!("{major}.{}.0", minor + 1)
}

fn new_release() -> Release {
    Release {
        version: next(),
        image: format!(
            "ghcr.io/tenir-dev/tenir:{}@sha256:{}",
            next(),
            "2".repeat(64)
        ),
    }
}

/// This release's packs with the `tenir` pack at the next release.
fn newer() -> Index {
    let text = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/tenir/pack.yaml"),
    )
    .unwrap();
    let ours = format!("release: v{}", env!("CARGO_PKG_VERSION"));
    assert!(text.contains(&ours));
    let moved = text.replace(&ours, &format!("release: v{}", next()));
    let index = Index::builtin_with([("tenir/pack.yaml".to_owned(), moved.clone())]).unwrap();
    assert_eq!(
        index.get("tenir").unwrap().pin.version(),
        format!("v{}", next()),
        "the override:\n{}",
        &moved[..moved.len().min(300)]
    );
    index
}

// The installed release predates keeper ingress. Its image step must not
// need to know about a file introduced by the incoming release.
fn older() -> Index {
    let pack = include_str!("../../../packs/tenir/pack.yaml").replace("keeper-ingress.yaml, ", "");
    Index::builtin_with([("tenir/pack.yaml".to_owned(), pack)]).unwrap()
}

fn packs_for(release: &str) -> Index {
    if release == next() { newer() } else { older() }
}

/// The gate as `tenir verify` runs it, with the packs of the newer of the
/// base's and the head's release, as the record's CI picks its image.
fn gate() -> Box<GateFn> {
    Box::new(|input| {
        let read = |revision: &str| Snapshot::from_git(input.repository, revision);
        let (base, _) = read(&input.base.0).unwrap();
        let (head, _) = read(&input.head.0).unwrap();
        let lab = Name::new("lab").unwrap();
        let release = |s: &Snapshot| {
            s.platforms
                .get(&lab)
                .map(|p| p.release.clone())
                .unwrap_or_default()
        };
        // The gate judges with the newer of the base's release and the head's,
        // compared by their numbers as `tenir follows` does, so that 0.10.0
        // is newer than 0.9.0.
        let numbers = |s: &str| -> Vec<u64> {
            s.split('.')
                .map(|part| part.parse().unwrap_or_default())
                .collect()
        };
        let (base, head) = (release(&base), release(&head));
        let newer = if numbers(&head) > numbers(&base) {
            head
        } else {
            base
        };
        let packs = packs_for(&newer);
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: tenir_keeper::now(),
        };
        let report = match tenir_packs::gate::judge(
            input.repository,
            &input.base.0,
            &input.head.0,
            asked,
            &packs,
            &|_, _| Vec::new(),
        ) {
            Ok(report) => report,
            Err(summary) => return Gate::Failed { summary },
        };
        if report.passed {
            Gate::Passed
        } else {
            Gate::Failed {
                summary: report.to_text(),
            }
        }
    })
}

fn built() -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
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
                out.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records/trees/built");
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files.remove("platform/lab/system/tenir/keeper-ingress.yaml");
    let (record, errors) = Snapshot::from_files(files.clone());
    assert!(errors.is_empty(), "{errors:#?}");
    let tree = render(&record, &Name::new("lab").unwrap(), &older(), &ArgoCd).unwrap();
    for (path, bytes) in tree.files {
        files.insert(path.to_string(), bytes);
    }
    files.into_iter().map(|(k, v)| (k, Some(v))).collect()
}

type Moving = Keeper<LocalHost, GitDir, Applies, Checks>;

fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    }
}

fn keeper(host: LocalHost, packs: Index, image: &str, image_fails: bool) -> Moving {
    let source = GitDir(host.repository().to_owned());
    let inputs = Inputs {
        keeper_image: image.into(),
        keeper_identity: "spiffe://cluster.local/ns/tenir-system/sa/tenir-keeper".into(),
        record_repository: "https://github.com/acme/record.git".into(),
        default_storage_class: Some("standard".into()),
        gitops_present: true,
        today: None,
        also: vec!["tenir".into()],
        registry_endpoints: Vec::new(),
        registry_read: false,
        issuer: Default::default(),
        for_models: None,
    };
    Keeper::new(Name::new("lab").unwrap(), host, source, packs)
        .with(
            Applies(std::sync::atomic::AtomicBool::new(true)),
            Checks { image_fails },
            inputs,
        )
        .with_releases(Arc::new(Out(vec![new_release()])))
}

/// Ticks until the keeper is idle, or waits for the new release, approving
/// as ops what waits for them. Gives the titles it opened and the last
/// status.
async fn drive(keeper: &Moving) -> (Vec<String>, Status) {
    let mut opened = Vec::new();
    for _ in 0..80 {
        let status = keeper.tick().await;
        match &status {
            Status::Opened { title, .. } => opened.push(title.clone()),
            Status::Idle { .. } | Status::HeldBack { .. } => return (opened, status),
            Status::Checking { why, .. } if why.contains("whose keeper continues") => {
                return (opened, status);
            }
            Status::Failed { error } => panic!("{error}"),
            Status::Waiting {
                change,
                title,
                gate,
            } => {
                assert!(
                    format!("{gate:?}").contains("approval from ops"),
                    "{title}: {gate:?}"
                );
                let open = keeper.host.all_open_changes().await.unwrap();
                let found = open.iter().find(|c| c.change.number == *change).unwrap();
                keeper.host.approve(&found.change, "avery").unwrap();
            }
            _ => {}
        }
    }
    panic!("the keeper did not settle: {opened:#?}");
}

async fn head(keeper: &Moving) -> Snapshot {
    let head = keeper.host.head().await.unwrap();
    let (record, errors) = Snapshot::from_git(keeper.host.repository(), &head.0).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

#[tokio::test]
async fn tenir_moves_itself_and_the_new_release_continues_from_the_changelog_entry() {
    let dir = TempDir::new().unwrap();
    let lab = Name::new("lab").unwrap();
    let host = LocalHost::create(dir.path(), &built(), "tenir[bot]", identity(), gate()).unwrap();
    let old = keeper(host, older(), OLD_IMAGE, false);
    let (opened, waits) = drive(&old).await;
    let ours = format!("v{}", env!("CARGO_PKG_VERSION"));
    assert!(
        opened.contains(&format!("Install tenir {ours}: done")),
        "the keeper first carries Tenir: {opened:#?}"
    );
    assert_eq!(
        opened.last().map(String::as_str),
        Some(format!("Move tenir v{}: the image step", next()).as_str()),
        "{opened:#?}"
    );
    assert!(
        matches!(&waits, Status::Checking { step, .. } if step == "keeper"),
        "the old keeper leaves the rest to the new one: {waits:?}"
    );
    let moving = head(&old).await;
    let policy = "platform/lab/system/tenir/keeper-ingress.yaml";
    assert!(!moving.files.contains_key(policy));
    let tenir = moving.platforms[&lab].component("tenir").unwrap();
    assert_eq!(tenir.version, ours, "the image step is the old release's");
    assert_eq!(
        tenir.parameters.get("image"),
        Some(&Parameter::Text(new_release().image))
    );
    assert_ne!(
        moving.platforms[&lab].release,
        next(),
        "the new release writes its release, not the old one"
    );
    let keeper_file =
        String::from_utf8_lossy(&moving.files["platform/lab/system/tenir/keeper.yaml"])
            .into_owned();
    assert!(keeper_file.contains(&new_release().image), "{keeper_file}");

    // The keeper restarts on the new release, on the same record.
    let host = LocalHost::open(dir.path(), "tenir[bot]", identity(), gate()).unwrap();
    let new = keeper(host, newer(), &new_release().image, false);
    let (opened, status) = drive(&new).await;
    assert!(
        opened.len() >= 2,
        "{opened:#?}: {status:?}; the new keeper's tenir pin is {}, the change targets {:?}",
        new.packs.get("tenir").unwrap().pin.version(),
        head(&new).await.platforms[&lab]
            .component("tenir")
            .and_then(|c| c.change.as_ref())
            .and_then(|c| c.target.clone())
    );
    assert_eq!(
        opened[..2],
        [
            format!("Move tenir v{}: the keeper step", next()),
            format!("Move tenir v{}: done", next())
        ],
        "{opened:#?}"
    );
    let moved = head(&new).await;
    assert!(String::from_utf8_lossy(&moved.files[policy]).contains("kind: NetworkPolicy"));
    let platform = &moved.platforms[&lab];
    let tenir = platform.component("tenir").unwrap();
    assert_eq!(tenir.version, format!("v{}", next()));
    assert!(tenir.change.is_none());
    assert_eq!(platform.release, next());
    let entry = moved
        .changelog
        .iter()
        .find(|((_, id), _)| id.as_str().contains("upgrade-tenir"))
        .map(|(_, e)| e)
        .expect("the move's changelog entry");
    assert_eq!(entry.outcome, Some(Outcome::Done));
    let steps: Vec<&str> = entry.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(steps, ["image", "keeper"]);
}

#[tokio::test]
async fn a_new_release_that_does_not_start_is_reverted_by_the_old_one_with_one_decision() {
    let dir = TempDir::new().unwrap();
    let lab = Name::new("lab").unwrap();
    let host = LocalHost::create(dir.path(), &built(), "tenir[bot]", identity(), gate()).unwrap();
    let old = keeper(host, older(), OLD_IMAGE, true);
    let (opened, _) = drive(&old).await;
    assert!(
        opened
            .iter()
            .any(|t| *t == format!("Move tenir v{}: the image step failed its checks", next())),
        "{opened:#?}"
    );
    let record = head(&old).await;
    let tenir = record.platforms[&lab].component("tenir").unwrap();
    assert!(tenir.change.is_none(), "the move is reverted");
    assert_eq!(
        tenir.parameters.get("image"),
        Some(&Parameter::Text(OLD_IMAGE.into())),
        "the keeper keeps its image"
    );
    let open: Vec<_> = record
        .decisions
        .iter()
        .filter(|(_, d)| d.is_open() && d.owner.to_string() == "ops")
        .collect();
    assert_eq!(open.len(), 1, "one decision for ops");
}

/// A new image whose keeper never becomes ready leaves the old keeper
/// running beside it, which reverts its own move once the step's time is
/// up: the Deployment never stays healthy, so its step fails.
#[tokio::test]
async fn a_move_whose_new_keeper_never_becomes_ready_is_undone_by_the_old_one() {
    let dir = TempDir::new().unwrap();
    let lab = Name::new("lab").unwrap();
    let host = LocalHost::create(dir.path(), &built(), "tenir[bot]", identity(), gate()).unwrap();
    let mut old = keeper(host, older(), OLD_IMAGE, false);
    // Healthy until the move opens.
    let mut opened = Vec::new();
    for _ in 0..40 {
        match old.tick().await {
            Status::Opened { title, .. } => {
                let moving = title.starts_with("Move tenir");
                opened.push(title);
                if moving {
                    break;
                }
            }
            Status::Waiting { change, .. } => {
                let open = old.host.all_open_changes().await.unwrap();
                let found = open.iter().find(|c| c.change.number == change).unwrap();
                old.host.approve(&found.change, "avery").unwrap();
            }
            Status::Failed { error } => panic!("{error}"),
            _ => {}
        }
    }
    assert!(
        opened.iter().any(|t| t.starts_with("Move tenir")),
        "{opened:#?}"
    );
    // From the image step on, the new keeper's pod is never ready.
    old.gitops
        .0
        .store(false, std::sync::atomic::Ordering::SeqCst);
    old.apply_within = std::time::Duration::ZERO;
    let (more, _) = drive(&old).await;
    opened.extend(more);
    assert!(
        opened
            .iter()
            .any(|t| *t == format!("Move tenir v{}: the image step failed its checks", next())),
        "{opened:#?}"
    );
    let record = head(&old).await;
    let tenir = record.platforms[&lab].component("tenir").unwrap();
    assert!(tenir.change.is_none(), "the move is reverted");
    assert_eq!(
        tenir.parameters.get("image"),
        Some(&Parameter::Text(OLD_IMAGE.into())),
        "the keeper keeps its image"
    );
    // The Deployment rolls with the old pod up until the new one is ready.
    let keeper =
        String::from_utf8(record.files["platform/lab/system/tenir/keeper.yaml"].clone()).unwrap();
    assert!(
        keeper.contains("type: RollingUpdate") && keeper.contains("maxUnavailable: 0"),
        "{keeper}"
    );
}
