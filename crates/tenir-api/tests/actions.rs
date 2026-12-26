// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Every action asks the charter first: one by someone the charter does not
//! name is refused before any pull request is opened. Each makes the pull
//! request that the CLI's command makes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use tenir_api::actions::{self, Edit, PinTo};
use tenir_api::said::WaitsAlready;
use tenir_api::{Refused, host};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{Gate, GitHost};
use tenir_record::values::{Login, Timestamp, WorkloadRef};
use tenir_record::{Name, Snapshot};

fn files() -> BTreeMap<String, Vec<u8>> {
    tree_files("lab")
}

fn tree_files(tree: &str) -> BTreeMap<String, Vec<u8>> {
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/records/trees")
        .join(tree);
    let mut files = BTreeMap::new();
    walk(&root, &root, &mut files);
    files
}

fn record() -> Snapshot {
    let (record, errors) = Snapshot::from_files(files());
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

fn login(name: &str) -> Login {
    Login::parse(name).unwrap()
}

#[test]
fn an_action_the_charter_does_not_allow_is_refused_first() {
    let record = record();
    let carol = login("carol");
    let alice = login("alice");
    let notes = WorkloadRef::parse("growth/release-notes").unwrap();
    let growth = Name::new("growth").unwrap();
    let at = Timestamp::parse("2026-11-20T08:00:00Z").unwrap();
    let pin = PinTo {
        component: "ax".into(),
        version: "68877621f9e2".into(),
        until: None,
        reason: None,
    };
    let refusals: Vec<(&str, anyhow::Result<()>)> = vec![
        (
            "declare",
            actions::declare(
                &record,
                &carol,
                "ghcr.io/acme/notes:1",
                &growth,
                &Name::new("notes").unwrap(),
            )
            .map(drop),
        ),
        ("accept", actions::accept(&record, &carol, &notes)),
        (
            "decide",
            actions::decide(
                &record,
                &carol,
                "20261120-growth-memory",
                "raise-allocation",
                at,
            )
            .map(drop),
        ),
        ("pin", actions::pin(&record, &alice, &pin).map(drop)),
        ("hold", actions::hold(&record, &alice).map(drop)),
        ("release", actions::release(&record, &carol).map(drop)),
        ("retire", actions::retire(&record, &carol, &notes).map(drop)),
        (
            "a new version",
            actions::new_version(&record, &carol, &notes, "ghcr.io/acme/notes@sha256:aaaa")
                .map(drop),
        ),
    ];
    for (what, found) in refusals {
        let error = found.expect_err(what);
        assert!(
            error.downcast_ref::<Refused>().is_some(),
            "{what}: {error:#}"
        );
    }
}

#[test]
fn each_action_makes_the_pull_request_the_cli_made() {
    let record = record();
    let alice = login("alice");
    let ops = login("avery");
    let notes = WorkloadRef::parse("growth/release-notes").unwrap();
    let growth = Name::new("growth").unwrap();
    let declared = actions::declare(
        &record,
        &alice,
        "ghcr.io/acme/notes:1",
        &growth,
        &actions::name_of("ghcr.io/acme/notes:1").unwrap(),
    )
    .unwrap();
    assert_eq!(declared.branch, "declare/growth/notes");
    assert_eq!(declared.title, "Declare growth/notes");
    assert!(
        declared
            .files
            .contains_key("workloads/growth/notes/workload.yaml")
    );
    let decided = actions::decide(
        &record,
        &alice,
        "20261120-growth-memory",
        "raise-allocation",
        Timestamp::parse("2026-11-20T08:00:00Z").unwrap(),
    )
    .unwrap();
    assert_eq!(decided.branch, "decide/20261120-growth-memory/alice");
    assert_eq!(
        decided.title,
        "Decide 20261120-growth-memory: raise-allocation"
    );
    let held = actions::hold(&record, &ops).unwrap().change().unwrap();
    assert_eq!(held.branch, "hold/lab/avery");
    assert_eq!(held.title, "Hold lab");
    let text = String::from_utf8(held.files["charter/lab.yaml"].clone().unwrap()).unwrap();
    assert!(text.contains("state: held"));
    let pinned = actions::pin(
        &record,
        &ops,
        &PinTo {
            component: "ax".into(),
            version: "68877621f9e2".into(),
            until: Some("2027-01-31".into()),
            reason: None,
        },
    )
    .unwrap()
    .change()
    .unwrap();
    assert_eq!(pinned.branch, "pin/lab/ax/avery");
    assert_eq!(pinned.title, "Pin ax at 68877621f9e2 until 2027-01-31");
    let retired = actions::retire(&record, &alice, &notes).unwrap();
    assert_eq!(retired.branch, "retire/growth/release-notes/alice");
    assert!(
        retired.files.values().all(Option::is_none),
        "a retirement deletes"
    );
    let version = actions::new_version(&record, &alice, &notes, "ghcr.io/acme/notes@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
    let text = String::from_utf8(
        version.files["workloads/growth/release-notes/workload.yaml"]
            .clone()
            .unwrap(),
    )
    .unwrap();
    assert!(
        text.contains("image: ghcr.io/acme/notes@sha256:bbbb"),
        "{text}"
    );
}

#[test]
fn a_new_version_replaces_an_image_written_on_the_line_after_its_key() {
    // Tenir's drafts write a long reference on a line of its own.
    let path = "workloads/growth/release-notes/workload.yaml";
    let old = "ghcr.io/acme/agents/release-notes@sha256:9f2c1b7e4a3d5f6081726354a5b6c7d8e9f0a1b2c3d4e5f60718293a4b5c6d7e";
    let mut files = files();
    let text = String::from_utf8(files[path].clone()).unwrap();
    let split = text.replace(&format!("image: {old}"), &format!("image:\n  {old}"));
    assert_ne!(split, text, "the fixture names {old}");
    files.insert(path.to_owned(), split.into_bytes());
    let (record, errors) = Snapshot::from_files(files);
    assert!(errors.is_empty(), "{errors:#?}");
    let notes = WorkloadRef::parse("growth/release-notes").unwrap();
    let new = "ghcr.io/acme/agents/release-notes@sha256:0000000000000000000000000000000000000000000000000000000000000001";
    let change = actions::version(
        &record,
        &notes,
        new,
        "asked/version/growth/release-notes".into(),
        "alice in Slack: move growth/release-notes",
    )
    .unwrap();
    let changed = String::from_utf8(change.files[path].clone().unwrap()).unwrap();
    assert!(changed.contains(&format!("image: {new}\n")), "{changed}");
    assert!(!changed.contains(old), "the old image is gone: {changed}");
}

#[tokio::test]
async fn a_refused_action_opens_nothing_and_an_allowed_one_merges_on_the_local_host() {
    let dir = TempDir::new().unwrap();
    let files = files().into_iter().map(|(k, v)| (k, Some(v))).collect();
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let record = host::local_record(&host).await.unwrap();
    let notes = WorkloadRef::parse("growth/release-notes").unwrap();
    assert!(actions::retire(&record, &login("carol"), &notes).is_err());
    assert!(
        host.all_open_changes().await.unwrap().is_empty(),
        "nothing opened"
    );
    let change = actions::retire(&record, &login("alice"), &notes).unwrap();
    let opened = host::open_local(&host, "alice", change).await.unwrap();
    assert!(opened.merged);
    let after = host::local_record(&host).await.unwrap();
    assert!(after.workload("growth", "release-notes").is_none());
}

/// A person's second action of a kind opens a pull request of its own: ops
/// hold the cluster, release it, and hold it again.
#[tokio::test]
async fn a_second_action_of_the_same_kind_opens_its_own_pull_request() {
    let dir = TempDir::new().unwrap();
    let files = files().into_iter().map(|(k, v)| (k, Some(v))).collect();
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let ops = login("avery");
    for step in ["hold", "release", "hold again"] {
        let record = host::local_record(&host).await.unwrap();
        let change = if step == "release" {
            actions::release(&record, &ops)
        } else {
            actions::hold(&record, &ops)
        }
        .unwrap()
        .change()
        .unwrap();
        let opened = host::open_local(&host, "avery", change).await;
        assert!(
            opened.as_ref().is_ok_and(|o| o.merged),
            "{step}: {opened:?}"
        );
    }
    let after = host::local_record(&host).await.unwrap();
    assert!(after.charters[&Name::new("lab").unwrap()].is_held());
}

/// What the charter says already opens nothing, and says what is so: a hold
/// of a held cluster, a release of one that is not, the same pin again.
#[tokio::test]
async fn what_is_so_already_opens_nothing() {
    let dir = TempDir::new().unwrap();
    let files = files().into_iter().map(|(k, v)| (k, Some(v))).collect();
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Passed),
    )
    .unwrap();
    let ops = login("avery");
    let already = |asked: Edit| match asked {
        Edit::Already(so) => so,
        Edit::Change(change) => panic!("it opens {}", change.title),
    };
    let pin = |version: &str, until: Option<&str>| PinTo {
        component: "ax".into(),
        version: version.into(),
        until: until.map(str::to_owned),
        reason: None,
    };
    let record = host::local_record(&host).await.unwrap();
    assert_eq!(
        already(actions::release(&record, &ops).unwrap()),
        "Tenir is not held on lab, so there is nothing to release."
    );
    let hold = actions::hold(&record, &ops).unwrap().change().unwrap();
    host::open_local(&host, "avery", hold).await.unwrap();
    let record = host::local_record(&host).await.unwrap();
    let kept = pin("68877621f9e2", Some("2027-01-31"));
    let pinned = actions::pin(&record, &ops, &kept).unwrap();
    host::open_local(&host, "avery", pinned.change().unwrap())
        .await
        .unwrap();
    let record = host::local_record(&host).await.unwrap();
    assert_eq!(
        already(actions::hold(&record, &ops).unwrap()),
        "Tenir is held on lab already."
    );
    assert_eq!(
        already(actions::pin(&record, &ops, &pin("68877621f9e2", Some("2027-01-31"))).unwrap()),
        "ax is pinned at 68877621f9e2 until 2027-01-31 already."
    );
    // The same version for good, or another version, is another pin.
    for other in [pin("68877621f9e2", None), pin("1a2b3c4d5e6f", None)] {
        let error = actions::pin(&record, &ops, &other).unwrap_err().to_string();
        assert!(
            error.starts_with("ax is pinned at 68877621f9e2 until 2027-01-31, not at")
                && error.ends_with("change or delete that pin in charter/lab.yaml first"),
            "{error}"
        );
    }
    // Whoever may not hold it is told so, held or not.
    let error = actions::hold(&record, &login("alice")).unwrap_err();
    assert!(error.downcast_ref::<Refused>().is_some(), "{error:#}");
}

/// Another pin of a component while the first waits for its gate opens
/// nothing beside it, and leaves the first as its reviewers saw it.
#[tokio::test]
async fn a_second_action_leaves_the_first_pull_request_as_it_was() {
    let dir = TempDir::new().unwrap();
    let files = files().into_iter().map(|(k, v)| (k, Some(v))).collect();
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        Identity {
            name: "tenir[bot]".into(),
            email: "tenir@example.test".into(),
        },
        Box::new(|_| Gate::Pending),
    )
    .unwrap();
    let ops = login("avery");
    let record = host::local_record(&host).await.unwrap();
    let pin = |version: &str| {
        let to = PinTo {
            component: "ax".into(),
            version: version.into(),
            until: None,
            reason: None,
        };
        actions::pin(&record, &ops, &to).unwrap().change().unwrap()
    };
    let first = host.open_change_as(pin("68877621f9e2"), "avery").unwrap();
    let head = host.change(&first).await.unwrap().head;
    for (version, same) in [("68877621f9e2", true), ("1a2b3c4d5e6f", false)] {
        let error = host::open_only_local(&host, "avery", pin(version)).unwrap_err();
        let waits = error.downcast_ref::<WaitsAlready>().unwrap();
        assert_eq!((waits.number, waits.same), (first.number, same), "{waits}");
    }
    assert_eq!(
        host.change(&first).await.unwrap().head,
        head,
        "the first is as its reviewers saw it"
    );
}

/// A task's retirement keeps its sentence: Tenir takes it off the platform.
#[test]
fn a_tasks_retirement_says_tenir_takes_it_off_the_platform() {
    let record = record();
    let notes = WorkloadRef::parse("growth/release-notes").unwrap();
    assert!(!actions::serves_placed(&record, &notes));
    let change = actions::retire(&record, &login("alice"), &notes).unwrap();
    assert_eq!(
        change.body,
        "alice retires growth/release-notes: Tenir takes it off the platform once this merges."
    );
}

/// A placed agent that serves its callers is not taken off the platform when
/// its files go: its retirement says what happens instead.
#[test]
fn a_placed_agents_retirement_does_not_promise_what_tenir_cannot_do() {
    let (record, errors) = Snapshot::from_files(tree_files("agents-placed"));
    assert!(errors.is_empty(), "{errors:#?}");
    let helper = WorkloadRef::parse("growth/release-helper").unwrap();
    assert!(actions::serves_placed(&record, &helper));
    let change = actions::retire(&record, &login("alice"), &helper).unwrap();
    assert!(
        !change.body.contains("Tenir takes it off the platform"),
        "{}",
        change.body
    );
    assert!(
        change.body.contains("cannot yet take a placed agent"),
        "{}",
        change.body
    );
    assert!(
        change.body.contains("keeps serving its callers"),
        "{}",
        change.body
    );
    assert!(
        change.files.values().all(Option::is_none),
        "it still deletes"
    );
}

fn tree(name: &str) -> Snapshot {
    let (record, errors) = Snapshot::from_files(tree_files(name));
    assert!(errors.is_empty(), "{errors:#?}");
    record
}

const TASKS_WORDS: &str =
    "alice retires growth/release-helper: Tenir takes it off the platform once this merges.";

/// An agent still tried before it serves comes off as a task does, so its
/// retirement keeps the task's words.
#[test]
fn the_retirement_of_an_agent_still_tried_before_it_serves_keeps_the_tasks_words() {
    let mut record = tree("agents-placed");
    for platform in record.platforms.values_mut() {
        for agent in &mut platform.agents {
            agent.trying = true;
        }
    }
    let helper = WorkloadRef::parse("growth/release-helper").unwrap();
    assert!(!actions::serves_placed(&record, &helper));
    let change = actions::retire(&record, &login("alice"), &helper).unwrap();
    assert_eq!(change.body, TASKS_WORDS);
}

/// An agent accepted and not placed has nothing placed to keep.
#[test]
fn the_retirement_of_an_agent_accepted_and_not_placed_keeps_the_tasks_words() {
    let record = tree("agents-accepted");
    let helper = WorkloadRef::parse("growth/release-helper").unwrap();
    assert!(!actions::serves_placed(&record, &helper));
    let change = actions::retire(&record, &login("alice"), &helper).unwrap();
    assert_eq!(change.body, TASKS_WORDS);
}

/// A file that became a task while its agent entry is still placed: the
/// entry stays, so the retirement says so.
#[test]
fn the_retirement_of_a_file_that_became_a_task_says_what_its_placed_agent_does() {
    let mut record = tree("agents-placed");
    let helper = WorkloadRef::parse("growth/release-helper").unwrap();
    record
        .workloads
        .get_mut(&helper)
        .unwrap()
        .workload
        .workload_type = tenir_record::charter::WorkloadType::Task;
    assert!(actions::serves_placed(&record, &helper));
    let change = actions::retire(&record, &login("alice"), &helper).unwrap();
    assert!(
        change.body.contains("cannot yet take a placed agent"),
        "{}",
        change.body
    );
}
