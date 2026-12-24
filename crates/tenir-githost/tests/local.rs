// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use tempfile::TempDir;
use tenir_githost::local::LocalHost;
use tenir_githost::repo::{Identity, run};
use tenir_githost::{Error, Files, Gate, GitHost, NewChange, State};
use tenir_record::RecordPath;
use tenir_record::values::Timestamp;

fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    }
}

/// A gate that fails a change that touches a file named `refused`, and
/// otherwise passes once someone has approved, as a charter that asks would.
fn host(dir: &TempDir) -> LocalHost {
    let files: Files = BTreeMap::from([(
        "charter/lab.yaml".to_owned(),
        Some(b"kind: Charter\n".to_vec()),
    )]);
    LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        identity(),
        Box::new(|input| {
            if input.paths.iter().any(|p| p.ends_with("refused")) {
                Gate::Failed {
                    summary: "a refused file".into(),
                }
            } else if input.approvals.is_empty() {
                Gate::Failed {
                    summary: "waiting for ops".into(),
                }
            } else {
                Gate::Passed
            }
        }),
    )
    .expect("a local host")
}

fn change(branch: &str, path: &str) -> NewChange {
    NewChange {
        branch: branch.into(),
        title: format!("Write {path}"),
        body: String::new(),
        files: BTreeMap::from([(path.to_owned(), Some(b"generated\n".to_vec()))]),
    }
}

fn file_on_main(host: &LocalHost, path: &str) -> Option<String> {
    run(host.repository(), &["show", &format!("main:{path}")]).ok()
}

#[tokio::test]
async fn opens_approves_and_merges() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let before = host.head().await.unwrap();
    let opened = host
        .open_change(change("tenir/ax", "platform/lab/system/ax/server.yaml"))
        .await
        .unwrap();
    let status = host.change(&opened).await.unwrap();
    assert_eq!(status.state, State::Open);
    assert_eq!(status.paths, ["platform/lab/system/ax/server.yaml"]);
    assert_eq!(
        status.gate,
        Gate::Failed {
            summary: "waiting for ops".into()
        }
    );

    host.approve(&opened, "avery").unwrap();
    let status = host.change(&opened).await.unwrap();
    assert_eq!(status.approvals, ["avery"]);
    assert_eq!(status.gate, Gate::Passed);
    assert_eq!(status.merged_at, None, "an open change has not merged");

    let merging = Timestamp::now();
    let merged = host.merge(&opened).await.unwrap();
    assert_ne!(merged, before);
    assert_eq!(host.head().await.unwrap(), merged);
    let status = host.change(&opened).await.unwrap();
    assert_eq!(status.state, State::Merged);
    assert!(
        status
            .merged_at
            .is_some_and(|at| merging <= at && at <= Timestamp::now()),
        "it says when it merged: {:?}",
        status.merged_at
    );
    assert_eq!(
        file_on_main(&host, "platform/lab/system/ax/server.yaml").as_deref(),
        Some("generated\n")
    );
}

#[tokio::test]
async fn refuses_to_merge_what_the_gate_fails() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let opened = host
        .open_change(change("tenir/bad", "platform/lab/refused"))
        .await
        .unwrap();
    host.approve(&opened, "avery").unwrap();
    let error = host.merge(&opened).await.unwrap_err();
    assert!(
        matches!(&error, Error::NotMergeable { why, .. } if why == "the gate failed: a refused file"),
        "{error}"
    );
    assert_eq!(host.change(&opened).await.unwrap().state, State::Open);
    assert_eq!(file_on_main(&host, "platform/lab/refused"), None);
}

#[tokio::test]
async fn a_closed_change_is_declined_and_never_merges() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let opened = host
        .open_change(change("tenir/x", "platform/lab/x.yaml"))
        .await
        .unwrap();
    host.approve(&opened, "avery").unwrap();
    host.close(&opened).unwrap();
    assert_eq!(host.change(&opened).await.unwrap().state, State::Closed);
    assert!(host.merge(&opened).await.is_err());
}

/// The keeper closes a change of its own as a person does, and its branch
/// stays. A merged change stays merged.
#[tokio::test]
async fn the_keeper_closes_a_change_and_its_branch_stays() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let opened = host
        .open_change(change("tenir/x", "platform/lab/x.yaml"))
        .await
        .unwrap();
    GitHost::close_change(&host, &opened).await.unwrap();
    assert_eq!(host.change(&opened).await.unwrap().state, State::Closed);
    assert!(host.has_branch("tenir/x").await.unwrap());

    let merged = host
        .open_change(change("tenir/y", "platform/lab/y.yaml"))
        .await
        .unwrap();
    host.approve(&merged, "avery").unwrap();
    host.merge(&merged).await.unwrap();
    assert!(GitHost::close_change(&host, &merged).await.is_err());
    assert_eq!(host.change(&merged).await.unwrap().state, State::Merged);
}

/// A push of what a pull request already holds adds no commit, so the
/// gate does not run again.
#[tokio::test]
async fn a_push_that_changes_nothing_adds_no_commit() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let path = "workloads/growth/notes/workload.yaml";
    let opened = host
        .open_change(change("declare/growth/notes", path))
        .await
        .unwrap();
    let opened_at = host.change(&opened).await.unwrap().head;

    let same = BTreeMap::from([(path.to_owned(), Some(b"generated\n".to_vec()))]);
    host.push_to_change(&opened, same).await.unwrap();
    assert_eq!(host.change(&opened).await.unwrap().head, opened_at);

    let drafted = BTreeMap::from([(path.to_owned(), Some(b"drafted\n".to_vec()))]);
    host.push_to_change(&opened, drafted.clone()).await.unwrap();
    let pushed_at = host.change(&opened).await.unwrap().head;
    assert_ne!(pushed_at, opened_at, "a change is pushed");
    host.push_to_change(&opened, drafted).await.unwrap();
    assert_eq!(host.change(&opened).await.unwrap().head, pushed_at);
}

#[tokio::test]
async fn pushes_to_a_change_lists_open_changes_and_takes_comments() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let system = host
        .open_change(change("tenir/system", "platform/lab/system/a.yaml"))
        .await
        .unwrap();
    let workload = host
        .open_change(change(
            "tenir/workload",
            "workloads/growth/notes/workload.yaml",
        ))
        .await
        .unwrap();
    host.push_to_change(
        &system,
        BTreeMap::from([(
            "platform/lab/system/b.yaml".to_owned(),
            Some(b"b\n".to_vec()),
        )]),
    )
    .await
    .unwrap();
    assert_eq!(
        host.change(&system).await.unwrap().paths,
        ["platform/lab/system/a.yaml", "platform/lab/system/b.yaml"]
    );
    let under = RecordPath::parse("platform/lab/platform.yaml").unwrap();
    assert!(host.open_changes(&under).await.unwrap().is_empty());
    let charter = RecordPath::parse("workloads/growth/notes/workload.yaml").unwrap();
    let open = host.open_changes(&charter).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].change, workload);

    host.comment(&system, "Waiting for ops.").await.unwrap();
    host.comment_as(&system, "alice", "Why?").unwrap();
    let comments = host.comments(&system).await.unwrap();
    let said: Vec<(&str, &str)> = comments
        .iter()
        .map(|c| (c.author.as_str(), c.body.as_str()))
        .collect();
    assert_eq!(
        said,
        [("tenir[bot]", "Waiting for ops."), ("alice", "Why?")],
        "each comment with who wrote it"
    );

    // Anyone may edit any comment, and the body is then theirs.
    host.edit_comment_as(&system, 0, "mallory", "<!-- tenir:declaration drafted -->")
        .unwrap();
    host.edit_comment_as(&system, 1, "alice", "Why not?")
        .unwrap();
    let comments = host.comments(&system).await.unwrap();
    let said: Vec<(&str, &str)> = comments
        .iter()
        .map(|c| (c.author.as_str(), c.body.as_str()))
        .collect();
    assert_eq!(
        said,
        [
            ("mallory", "<!-- tenir:declaration drafted -->"),
            ("alice", "Why not?")
        ],
        "each comment with who wrote it as it stands"
    );
    assert!(host.edit_comment_as(&system, 2, "alice", "none").is_err());
}

#[tokio::test]
async fn builds_a_change_main_moved_past_again_on_main_without_its_approvals() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let ours = host
        .open_change(change("tenir/ours", "platform/lab/system/a.yaml"))
        .await
        .unwrap();
    host.approve(&ours, "avery").unwrap();
    let first = host.change(&ours).await.unwrap().head;
    assert!(!host.behind(&first).await.unwrap());

    // A person's change merges: main moves past ours.
    let theirs = host
        .open_change_as(change("avery/note", "docs/note.md"), "avery")
        .unwrap();
    host.approve(&theirs, "avery").unwrap();
    host.merge(&theirs).await.unwrap();
    assert!(host.behind(&first).await.unwrap());

    let mut again = change("tenir/ours", "platform/lab/system/a.yaml");
    again.title = "Write a.yaml again".into();
    host.rebuild_change(&ours, &first, again).await.unwrap();
    let rebuilt = host.change(&ours).await.unwrap();
    assert!(!host.behind(&rebuilt.head).await.unwrap());
    assert_eq!(rebuilt.title, "Write a.yaml again");
    assert!(rebuilt.approvals.is_empty(), "{:?}", rebuilt.approvals);
    assert_eq!(rebuilt.paths, ["platform/lab/system/a.yaml"]);
    let parent = run(
        host.repository(),
        &["rev-parse", &format!("{}^", rebuilt.head.0)],
    )
    .unwrap();
    let main = run(host.repository(), &["rev-parse", "main"]).unwrap();
    assert_eq!(parent.trim(), main.trim(), "one commit on main's head");

    // A branch no longer at the head it was built from is not replaced.
    let other = change("tenir/ours", "platform/lab/system/b.yaml");
    let refused = host.rebuild_change(&ours, &first, other).await;
    assert!(matches!(refused, Err(Error::Git { .. })), "{refused:?}");
}

/// The gate sees everyone who pushed to a change: whoever opened it, and
/// each who pushed onto it since, the host's own identity among them.
#[tokio::test]
async fn the_gate_sees_who_pushed() {
    let dir = TempDir::new().unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let saw = seen.clone();
    let files: Files = BTreeMap::from([(
        "charter/lab.yaml".to_owned(),
        Some(b"kind: Charter\n".to_vec()),
    )]);
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        identity(),
        Box::new(move |input| {
            *saw.lock().unwrap() = input.pushers.to_vec();
            Gate::Pending
        }),
    )
    .unwrap();
    let opened = host
        .open_change_as(
            change(
                "declare/growth/notes",
                "workloads/growth/notes/workload.yaml",
            ),
            "alice",
        )
        .unwrap();
    let pushers = || seen.lock().unwrap().clone();
    host.change(&opened).await.unwrap();
    assert_eq!(pushers(), ["alice"]);
    let more = |path: &str| BTreeMap::from([(path.to_owned(), Some(b"more\n".to_vec()))]);
    host.push_to_change_as(&opened, more("workloads/growth/notes/a.yaml"), "mallory")
        .unwrap();
    host.push_to_change_as(&opened, more("workloads/growth/notes/b.yaml"), "alice")
        .unwrap();
    host.change(&opened).await.unwrap();
    assert_eq!(pushers(), ["alice", "mallory"]);
    host.push_to_change(&opened, more("workloads/growth/notes/c.yaml"))
        .await
        .unwrap();
    host.change(&opened).await.unwrap();
    assert_eq!(pushers(), ["alice", "mallory", "tenir[bot]"]);
}

/// Judging only when it runs, as GitHub's workflow does, the gate's verdict
/// stands through an approval. A request to run it again, a push and a merge
/// into main each judge again, and each request is kept with its head.
#[tokio::test]
async fn a_gate_that_judges_on_runs_keeps_its_verdict_through_an_approval() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir).judging_on_runs();
    let first = host.open_change(change("tenir/a", "a.yaml")).await.unwrap();
    let second = host.open_change(change("tenir/b", "b.yaml")).await.unwrap();
    let failed = Gate::Failed {
        summary: "waiting for ops".into(),
    };
    assert_eq!(host.change(&first).await.unwrap().gate, failed);
    assert!(host.gate_runs(&first).unwrap().is_empty());

    host.approve(&first, "avery").unwrap();
    assert_eq!(host.change(&first).await.unwrap().gate, failed);

    host.run_gate(&first).await.unwrap();
    let ran = host.change(&first).await.unwrap();
    assert_eq!(ran.gate, Gate::Passed);
    assert_eq!(host.gate_runs(&first).unwrap(), vec![ran.head.clone()]);

    // A push to the second judges it again: approved before, it passes now.
    host.approve(&second, "avery").unwrap();
    assert_eq!(host.change(&second).await.unwrap().gate, failed);
    host.push_to_change(
        &second,
        BTreeMap::from([("b.yaml".to_owned(), Some(b"more\n".to_vec()))]),
    )
    .await
    .unwrap();
    assert_eq!(host.change(&second).await.unwrap().gate, Gate::Passed);

    // A merge into main judges every open pull request again.
    let third = host.open_change(change("tenir/c", "c.yaml")).await.unwrap();
    host.approve(&third, "avery").unwrap();
    assert_eq!(host.change(&third).await.unwrap().gate, failed);
    host.merge(&first).await.unwrap();
    assert_eq!(host.change(&third).await.unwrap().gate, Gate::Passed);
    assert!(host.gate_runs(&third).unwrap().is_empty());
}

/// Judging each time it is read, the gate sees an approval at once; a
/// request to run it again is kept all the same.
#[tokio::test]
async fn a_request_to_run_the_gate_is_kept_with_its_head() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let opened = host.open_change(change("tenir/a", "a.yaml")).await.unwrap();
    host.approve(&opened, "avery").unwrap();
    let approved = host.change(&opened).await.unwrap();
    assert_eq!(approved.gate, Gate::Passed);
    host.run_gate(&opened).await.unwrap();
    host.run_gate(&opened).await.unwrap();
    assert_eq!(
        host.gate_runs(&opened).unwrap(),
        vec![approved.head.clone(), approved.head]
    );
}

/// Whether main holds the commit a change was made on: after main moves on
/// it still does, after main is moved back to that very commit too, and
/// after main is moved back past it no more.
#[tokio::test]
async fn it_says_whether_main_holds_the_commit_a_change_was_made_on() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let first = host.head().await.unwrap();
    merged(&host, "tenir/one").await;
    let base = host.head().await.unwrap();
    let opened = host
        .open_change(change("tenir/x", "platform/lab/x.yaml"))
        .await
        .unwrap();
    let status = host.change(&opened).await.unwrap();
    assert_eq!(status.base, base);
    assert_eq!(host.made_on_main(&status).await.unwrap(), Some(true));

    merged(&host, "tenir/two").await;
    assert_eq!(host.made_on_main(&status).await.unwrap(), Some(true));
    host.move_main(&base).unwrap();
    assert_eq!(host.made_on_main(&status).await.unwrap(), Some(true));
    host.move_main(&first).unwrap();
    assert_eq!(host.made_on_main(&status).await.unwrap(), Some(false));

    // A host that does not say what main was then cannot say this either.
    let mut unsaid = status;
    unsaid.base = tenir_githost::Revision::default();
    assert_eq!(host.made_on_main(&unsaid).await.unwrap(), None);
}

/// A change made before main moved on, and pushed to after: what counts is
/// the commit it was made on, not main's head at the push.
#[tokio::test]
async fn a_change_pushed_to_after_main_moved_on_was_made_where_it_began() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let made_on = host.head().await.unwrap();
    let opened = host
        .open_change(change("tenir/x", "platform/lab/x.yaml"))
        .await
        .unwrap();
    merged(&host, "tenir/one").await;
    let more: Files =
        BTreeMap::from([("platform/lab/y.yaml".to_owned(), Some(b"more\n".to_vec()))]);
    host.push_to_change(&opened, more).await.unwrap();
    let status = host.change(&opened).await.unwrap();
    assert_ne!(status.base, made_on);
    host.move_main(&made_on).unwrap();
    assert_eq!(host.made_on_main(&status).await.unwrap(), Some(true));
}

/// A closed change reopens while its branch is there as it was.
#[tokio::test]
async fn a_closed_change_reopens_while_its_branch_is_there() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let opened = host
        .open_change(change("tenir/x", "platform/lab/x.yaml"))
        .await
        .unwrap();
    assert!(host.reopen(&opened).is_err(), "it is open");
    host.close(&opened).unwrap();
    host.reopen(&opened).unwrap();
    assert_eq!(host.change(&opened).await.unwrap().state, State::Open);

    host.close(&opened).unwrap();
    host.delete_branch("tenir/x").await.unwrap();
    assert!(host.reopen(&opened).is_err(), "its branch is gone");
    assert_eq!(host.change(&opened).await.unwrap().state, State::Closed);
}

/// Opens a change on `branch`, approves it and merges it.
async fn merged(host: &LocalHost, branch: &str) {
    let opened = host
        .open_change(change(
            branch,
            &format!("docs/{}.md", branch.replace('/', "-")),
        ))
        .await
        .unwrap();
    host.approve(&opened, "avery").unwrap();
    host.merge(&opened).await.unwrap();
}

/// A person brings main into a pull request that main moved past, as
/// GitHub's "Update branch" does: the gate then reads the change's own
/// files over main as it is. A branch that holds main already is left.
#[tokio::test]
async fn a_person_brings_main_into_a_change_main_moved_past() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let declared = host
        .open_change_as(change("declare/growth/notes", "workloads/notes"), "alice")
        .unwrap();
    assert!(!host.bring_main_as(&declared, "alice").unwrap());
    let other = host
        .open_change(change("tenir/trial/growth/notes", "platform/lab"))
        .await
        .unwrap();
    host.approve(&other, "avery").unwrap();
    host.merge(&other).await.unwrap();
    let before = host.change(&declared).await.unwrap();
    assert!(before.paths.contains(&"workloads/notes".to_owned()));
    assert!(host.bring_main_as(&declared, "alice").unwrap());
    let after = host.change(&declared).await.unwrap();
    assert_ne!(after.head, before.head);
    // The change's own files are what it brings; main's are on it.
    assert_eq!(after.paths, ["workloads/notes"]);
    let held = run(
        host.repository(),
        &["show", &format!("{}:platform/lab", after.head.0)],
    )
    .unwrap();
    assert_eq!(held, "generated\n");
    assert!(!host.bring_main_as(&declared, "alice").unwrap());
}

/// Main cannot be brought in without a conflict: the merge is aborted,
/// nothing is pushed, the error says to bring main in by hand, and the
/// host's checkout is left clean, so that what follows still works there.
#[tokio::test]
async fn a_conflict_bringing_main_in_leaves_the_checkout_as_it_was() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let mut declared = change("declare/growth/notes", "workloads/notes");
    declared.files.insert(
        "charter/lab.yaml".into(),
        Some(b"kind: Charter # mine\n".to_vec()),
    );
    let declared = host.open_change_as(declared, "alice").unwrap();
    let mut other = change("tenir/other", "platform/lab");
    other.files.insert(
        "charter/lab.yaml".into(),
        Some(b"kind: Charter # theirs\n".to_vec()),
    );
    let other = host.open_change(other).await.unwrap();
    host.approve(&other, "avery").unwrap();
    host.merge(&other).await.unwrap();
    let before = host.change(&declared).await.unwrap();
    let error = host.bring_main_as(&declared, "alice").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("its changes and main's conflict"),
        "{error}"
    );
    assert_eq!(host.change(&declared).await.unwrap().head, before.head);
    // The checkout holds no merge under way: a later change opens and
    // merges there.
    let later = host
        .open_change(change("tenir/later", "platform/later"))
        .await
        .unwrap();
    host.approve(&later, "avery").unwrap();
    host.merge(&later).await.unwrap();
    assert!(host.bring_main_as(&declared, "alice").is_err());
}

/// A name that Git would quote is itself.
#[tokio::test]
async fn a_change_names_every_path_it_touches() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let opened = host
        .open_change(change("moves", "charter/le café.yaml"))
        .await
        .unwrap();
    let moved = [
        ("charter/lab.yaml".to_owned(), None),
        (
            "charter/other.yaml".to_owned(),
            Some(b"kind: Charter\n".to_vec()),
        ),
    ];
    host.push_to_change(&opened, moved.into()).await.unwrap();
    let status = host.change(&opened).await.unwrap();
    assert_eq!(status.paths, ["charter/le café.yaml", "charter/other.yaml"]);
    assert_eq!(status.moved_from, ["charter/lab.yaml"]);
}

/// A file that moved is under its new path, and where it was is beside that:
/// both folders are touched. A file with nothing in common is another one.
#[tokio::test]
async fn a_change_tells_where_the_files_that_moved_were() {
    let text = |n: usize| "a line of the file\n".repeat(n).into_bytes();
    let (notes, helper) = ("workloads/a/notes", "workloads/b/helper");
    for (from, to) in [(notes, helper), (helper, notes)] {
        let dir = TempDir::new().unwrap();
        let file = |folder: &str| format!("{folder}/workload.yaml");
        let record = Files::from([(file(from), Some(text(20)))]);
        let host = LocalHost::create(
            dir.path(),
            &record,
            "tenir[bot]",
            identity(),
            Box::new(|input| {
                assert_eq!(input.paths.len(), 1, "{:?}", input.paths);
                Gate::Pending
            }),
        )
        .unwrap();
        let mut moves = change("moves", &file(to));
        moves.files = Files::from([(file(from), None), (file(to), Some(text(19)))]);
        let opened = host.open_change(moves).await.unwrap();
        let status = host.change(&opened).await.unwrap();
        assert_eq!(status.paths, [file(to)]);
        assert_eq!(status.moved_from, [file(from)]);
        assert_eq!(
            status.folders().into_iter().collect::<Vec<_>>(),
            [notes, helper]
        );
        // Only the new one makes it a change of a workload's.
        let under = |path: &str| tenir_record::RecordPath::parse(path).unwrap();
        assert_eq!(host.open_changes(&under(&file(to))).await.unwrap().len(), 1);
        assert!(
            host.open_changes(&under(&file(from)))
                .await
                .unwrap()
                .is_empty()
        );
    }
}

/// Who posted a comment is known once somebody else edited it.
#[tokio::test]
async fn an_edited_comment_says_who_posted_it() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let opened = host.open_change(change("notes", "x.yaml")).await.unwrap();
    host.comment(&opened, "Tenir says this.").await.unwrap();
    let edits = [
        ("mallory", Some("tenir[bot]")),
        ("bob", Some("tenir[bot]")),
        ("tenir[bot]", None),
    ];
    for (editor, posted_by) in edits {
        host.edit_comment_as(&opened, 0, editor, "Said again.")
            .unwrap();
        let comment = host.comments(&opened).await.unwrap().remove(0);
        assert_eq!(comment.author, editor);
        assert_eq!(comment.posted_by.as_deref(), posted_by);
        assert_eq!(comment.is_edited_of("Tenir[bot]"), posted_by.is_some());
    }
}

/// A draft is committed only while the branch is at the head that it was
/// checked on.
#[tokio::test]
async fn a_push_on_a_head_that_moved_is_refused() {
    let dir = TempDir::new().unwrap();
    let host = host(&dir);
    let opened = host.open_change(change("notes", "x.yaml")).await.unwrap();
    let read = host.change(&opened).await.unwrap().head;
    let files = |text: &str| Files::from([("y.yaml".to_owned(), Some(text.into()))]);
    host.push_to_change_as(&opened, files("bob"), "bob")
        .unwrap();
    let head = host.change(&opened).await.unwrap().head;
    let refused = host.push_to_change_on(&opened, files("alice"), "alice", &read);
    let why = refused.unwrap_err().to_string();
    assert!(
        why.starts_with("pull request #1 changed while it was being accepted"),
        "{why}"
    );
    assert_eq!(host.change(&opened).await.unwrap().head, head);
    host.push_to_change_on(&opened, files("alice"), "alice", &head)
        .unwrap();
    assert_ne!(host.change(&opened).await.unwrap().head, head);
}
