// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a refused commit brought stays its own: a later commit of Tenir's
//! does not carry it onto the cluster, not even where the charter lets Tenir
//! make such a change alone. It is undone, or someone who may make it does.

use super::*;

const NOTES: &str = "workloads/growth/release-notes/workload.yaml";

/// Files of the record `lab` as it began, to put them back.
fn as_it_was(paths: &[&str]) -> Files {
    let record = tree(&fixtures().join("records/trees/lab"));
    paths
        .iter()
        .map(|path| ((*path).to_owned(), record.get(*path).cloned().flatten()))
        .collect()
}

/// growth's task with another CPU, inside the team's share: the charter lets
/// Tenir resize it alone, and a person only from the team.
fn resized(cpu: &str) -> Files {
    let mut files = as_it_was(&[NOTES]);
    let text = String::from_utf8(files[NOTES].clone().unwrap()).unwrap();
    let new = text.replace(
        "allocation: { cpu: \"1\"",
        &format!("allocation: {{ cpu: \"{cpu}\""),
    );
    assert_ne!(text, new);
    files.insert(NOTES.into(), Some(new.into_bytes()));
    files
}

/// Commits `files` straight to main, as the host then says that `login` did.
fn push_as(setup: &Setup, files: &Files, message: &str, login: &str) -> String {
    let pushed = push(&setup.bare, files, message);
    setup.keeper.host.say_brought(&pushed, pushed_by(login));
    pushed
}

/// `refused` is not applied: Tenir opens its decision, merges it, and the
/// cluster stays on `applied` with the decision on main.
async fn refused_and_decided(setup: &Setup, bad: &str, applied: &str) {
    let status = setup.keeper.tick().await;
    assert!(
        matches!(&status, Status::Opened { title, .. } if title.contains(&bad[..12])),
        "{status:?}"
    );
    let status = setup.keeper.tick().await;
    assert!(matches!(status, Status::Merged { .. }), "{status:?}");
    assert!(decision_about(&setup.bare, bad).is_some());
    stays_refused(setup, bad, applied).await;
}

/// Two more ticks leave the cluster on `applied`.
async fn stays_refused(setup: &Setup, bad: &str, applied: &str) {
    for _ in 0..2 {
        let status = setup.keeper.tick().await;
        assert_eq!(refused(&status), Some((bad, applied)), "{status:?}");
    }
    assert_eq!(setup.argo.applies("tenir-system"), applied);
    assert_eq!(setup.argo.applies("tenir-apps"), applied);
}

/// The next tick applies main's head, and may bring main a next one.
async fn applies_main(setup: &Setup) {
    let head = head(&setup.bare);
    let status = setup.keeper.tick().await;
    assert!(refused(&status).is_none(), "{status:?}");
    assert_eq!(setup.argo.applies("tenir-apps"), head, "{status:?}");
    assert_eq!(setup.argo.applies("tenir-system"), head, "{status:?}");
}

/// avery's answer to the decision about `commit`, pushed to main.
fn answer(setup: &Setup, commit: &str, option: &str) {
    let id = decision_about(&setup.bare, commit).unwrap();
    let path = format!("decisions/{id}.yaml");
    let (record, _) = Snapshot::from_git(&setup.bare, "main").unwrap();
    let mut text = String::from_utf8(record.files[&path].clone()).unwrap();
    text.push_str(&format!(
        "answer: {{ option: {option}, by: avery, at: {} }}\n",
        tenir_keeper::now()
    ));
    let files = BTreeMap::from([(path, Some(text.into_bytes()))]);
    push_as(setup, &files, "Answer", "avery");
}

#[tokio::test]
async fn a_resize_by_someone_off_the_team_is_not_carried_in_by_tenir_s_decision() {
    let setup = setup();
    let bad = push_as(&setup, &resized("2"), "Resize", "mallory");
    refused_and_decided(&setup, &bad, &setup.first).await;
    // Nor by another change of Tenir's, which the charter lets it make alone.
    merge(&setup, "tenir/patch", case("allowed-alone"), "tenir[bot]").await;
    stays_refused(&setup, &bad, &setup.first).await;
    assert!(setup.argo.pins().is_empty(), "{:?}", setup.argo.pins());
}

/// An approval of Tenir's pull request is for what that one shows.
#[tokio::test]
async fn an_approval_of_tenir_s_change_is_none_of_what_was_refused() {
    let setup = setup();
    let bad = push_as(&setup, &resized("2"), "Resize", "mallory");
    refused_and_decided(&setup, &bad, &setup.first).await;
    let tenirs = merge(&setup, "tenir/patch", case("allowed-alone"), "tenir[bot]").await;
    let approved = Brought {
        approvals: vec!["alice".into(), "avery".into()],
        ..pushed_by("tenir[bot]").unwrap()
    };
    setup.keeper.host.say_brought(&tenirs, Some(approved));
    stays_refused(&setup, &bad, &setup.first).await;
}

#[tokio::test]
async fn a_deleted_draft_is_not_carried_in_by_tenir_s_decision() {
    // A draft that ran past its three days, which Tenir may retire alone.
    let draft = "workloads/growth/triage/workload.yaml";
    let mut files = tree(&fixtures().join("records/trees/built"));
    let platform = files.get_mut("platform/lab/platform.yaml").unwrap();
    platform.as_mut().unwrap().extend_from_slice(
        format!(
            "workloads:\n  - workload: growth/triage\n    image: ghcr.io/acme/agents/triage:wrap-1-2@sha256:{d}\n    original: ghcr.io/acme/agents/triage@sha256:{c}\n    command: [python3]\n    finishWithin: 5m\n    allocation: {{ cpu: 250m, memory: 256Mi, atOnce: 1 }}\n    reach: {{}}\n    placedAt: 2026-01-01T00:00:00Z\n",
            c = "c".repeat(64),
            d = "d".repeat(64),
        )
        .as_bytes(),
    );
    assert!(files.contains_key(draft));
    let gone = BTreeMap::from([(draft.to_owned(), None)]);
    let start = || {
        let mut setup = of_files(&files, Argo::pinned_to, Box::new(|_| Gate::Passed));
        setup.keeper.ask_again_for = Duration::ZERO;
        setup
    };

    let setup = start();
    let bad = push_as(&setup, &gone, "Delete the draft", "mallory");
    refused_and_decided(&setup, &bad, &setup.first).await;
    // Put back, it is where it was.
    let back = BTreeMap::from([(draft.to_owned(), files[draft].clone())]);
    push_as(&setup, &back, "Put the draft back", "mallory");
    applies_main(&setup).await;

    // Tenir itself retires it, and so may its team.
    for login in ["tenir[bot]", "alice"] {
        let setup = start();
        push_as(&setup, &gone, "Retire the draft", login);
        applies_main(&setup).await;
    }
}

#[tokio::test]
async fn a_patch_of_the_platform_is_not_carried_in_by_tenir_s_decision() {
    let setup = setup();
    let bad = push_as(&setup, &case("allowed-alone"), "Raise the timeout", "avery");
    refused_and_decided(&setup, &bad, &setup.first).await;
    // No person writes the platform, so it is undone, by anyone.
    let paths: Vec<String> = case("allowed-alone").into_keys().collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    push_as(&setup, &as_it_was(&paths), "Put it back", "mallory");
    applies_main(&setup).await;
}

#[tokio::test]
async fn what_was_refused_moves_on_once_its_team_makes_it_or_it_is_undone() {
    for (files, login) in [
        // Of the team, with a change of their own to the same file.
        (resized("3"), "alice"),
        // Of the team, with something else: they brought main as it is.
        (
            BTreeMap::from([("docs/a.md".to_owned(), Some(b"a\n".to_vec()))]),
            "bob",
        ),
        // Whoever puts the file back as it was.
        (as_it_was(&[NOTES]), "mallory"),
    ] {
        for answered in [None, Some("keep")] {
            let setup = setup();
            let bad = push_as(&setup, &resized("2"), "Resize", "mallory");
            refused_and_decided(&setup, &bad, &setup.first).await;
            if let Some(option) = answered {
                answer(&setup, &bad, option);
                stays_refused(&setup, &bad, &setup.first).await;
            }
            push_as(&setup, &files, "Settle it", login);
            applies_main(&setup).await;
        }
    }
}

#[tokio::test]
async fn an_answered_revert_moves_main_on() {
    let setup = setup();
    let bad = push_as(&setup, &resized("2"), "Resize", "mallory");
    refused_and_decided(&setup, &bad, &setup.first).await;
    answer(&setup, &bad, "revert");
    let status = setup.keeper.tick().await;
    assert!(matches!(status, Status::Opened { .. }), "{status:?}");
    let status = setup.keeper.tick().await;
    assert!(matches!(status, Status::Merged { .. }), "{status:?}");
    applies_main(&setup).await;
    let (record, _) = Snapshot::from_git(&setup.bare, "main").unwrap();
    assert_eq!(
        Some(&record.files[NOTES]),
        as_it_was(&[NOTES])[NOTES].as_ref()
    );
}

/// What others brought after the refused commit, and may make, comes with
/// main once the refused change is undone, whoever undoes it.
#[tokio::test]
async fn what_others_may_make_is_not_held_against_them() {
    let setup = setup();
    // Ops alone may change who owns what, so no team's commit brings it in.
    let mut owners = as_it_was(&["CODEOWNERS"]);
    let text = owners.get_mut("CODEOWNERS").unwrap().as_mut().unwrap();
    text.extend_from_slice(b"/docs/ @mallory\n");
    let bad = push_as(&setup, &owners, "Own the docs", "mallory");
    merge(
        &setup,
        "declare/summarizer",
        case("owner-declares"),
        "alice",
    )
    .await;
    refused_and_decided(&setup, &bad, &setup.first).await;
    push_as(&setup, &as_it_was(&["CODEOWNERS"]), "Put it back", "carol");
    applies_main(&setup).await;
}

/// A decision is opened by Tenir and answered by its crew: rewritten or
/// answered by someone else, it is refused with the rest.
#[tokio::test]
async fn a_decision_that_someone_else_wrote_in_does_not_pass() {
    let setup = setup();
    let bad = push_as(&setup, &resized("2"), "Resize", "mallory");
    refused_and_decided(&setup, &bad, &setup.first).await;
    let id = decision_about(&setup.bare, &bad).unwrap();
    let path = format!("decisions/{id}.yaml");
    let (record, _) = Snapshot::from_git(&setup.bare, "main").unwrap();
    let text = String::from_utf8(record.files[&path].clone()).unwrap();
    let rewritten = text.replace("Leave main as it is", "Do as mallory says");
    assert_ne!(text, rewritten);
    let files = BTreeMap::from([(path, Some(rewritten.into_bytes()))]);
    push_as(&setup, &files, "Rewrite the decision", "mallory");
    push_as(&setup, &as_it_was(&[NOTES]), "Put the task back", "alice");
    stays_refused(&setup, &bad, &setup.first).await;
}

/// The charter that counts is the one of the commit the cluster runs.
#[tokio::test]
async fn a_refused_charter_lets_nobody_in() {
    let setup = setup();
    let charter = "charter/lab.yaml";
    let text = String::from_utf8(as_it_was(&[charter])[charter].clone().unwrap()).unwrap();
    let new = text
        .replace("ops: [avery]", "ops: [avery, mallory]")
        .replace("growth: [alice, bob]", "growth: [alice, bob, mallory]");
    assert_ne!(text, new);
    let files = BTreeMap::from([(charter.to_owned(), Some(new.into_bytes()))]);
    let bad = push_as(&setup, &files, "Join the crews", "mallory");
    refused_and_decided(&setup, &bad, &setup.first).await;
    push_as(&setup, &resized("2"), "Resize", "mallory");
    answer(&setup, &bad, "keep");
    stays_refused(&setup, &bad, &setup.first).await;
}

/// mallory's own pull request about something else, approved for that.
#[tokio::test]
async fn an_approval_of_something_else_is_none_of_what_was_refused() {
    let setup = setup();
    let bad = push_as(&setup, &resized("2"), "Resize", "mallory");
    refused_and_decided(&setup, &bad, &setup.first).await;
    let notes = BTreeMap::from([("docs/a.md".to_owned(), Some(b"a\n".to_vec()))]);
    let pushed = push(&setup.bare, &notes, "Notes");
    let approved = Brought {
        approvals: vec!["alice".into(), "avery".into()],
        ..pushed_by("mallory").unwrap()
    };
    setup.keeper.host.say_brought(&pushed, Some(approved));
    stays_refused(&setup, &bad, &setup.first).await;
}

/// The same, where the first of them passes by itself and the last does not
/// at first.
#[tokio::test]
async fn commits_that_came_at_once_stay_one_change_after_the_first_passed() {
    let setup = setup();
    let notes = BTreeMap::from([("docs/a.md".to_owned(), Some(b"a\n".to_vec()))]);
    let notes = push(&setup.bare, &notes, "Notes");
    push(&setup.bare, &resized("2"), "Resize");
    let last = push(&setup.bare, &resized("3"), "A little more");
    let by = |approvals: &[&str]| {
        Some(Brought {
            approvals: approvals.iter().map(|a| (*a).to_owned()).collect(),
            from: Some(setup.first.clone()),
            ..pushed_by("mallory").unwrap()
        })
    };
    let host = &setup.keeper.host;
    host.say_brought(&last, by(&[]));
    let status = setup.keeper.tick().await;
    assert!(matches!(status, Status::Opened { .. }), "{status:?}");
    assert_eq!(setup.argo.applies("tenir-apps"), notes);
    host.say_brought(&last, by(&["alice"]));
    setup.keeper.tick().await;
    assert_eq!(setup.argo.applies("tenir-apps"), last);
}

/// A pull request of several commits, each put on main by itself: the host
/// names who brought them for the last alone, and where main was before.
#[tokio::test]
async fn the_commits_that_came_at_once_are_one_change() {
    let setup = setup();
    push(&setup.bare, &resized("2"), "Resize");
    let last = push(&setup.bare, &resized("3"), "A little more");
    let approved = |from: Option<&str>| {
        Some(Brought {
            approvals: vec!["alice".into()],
            from: from.map(str::to_owned),
            ..pushed_by("mallory").unwrap()
        })
    };
    let host = &setup.keeper.host;
    host.say_brought(&last, approved(None));
    let status = setup.keeper.tick().await;
    assert!(matches!(status, Status::Opened { .. }), "{status:?}");
    host.say_brought(&last, approved(Some(&setup.first)));
    setup.keeper.tick().await;
    assert_eq!(setup.argo.applies("tenir-apps"), last);
}

/// Main is force-pushed to a history without the commit the cluster runs:
/// what differs from it is nobody's that the keeper knows of. One decision
/// opens, and the ways on are the same.
#[tokio::test]
async fn a_history_that_was_replaced_is_not_carried_in_either() {
    for way_on in ["revert", "fix", "put back"] {
        let setup = setup();
        let good = merge(&setup, "tenir/patch", case("allowed-alone"), "tenir[bot]").await;
        applies_main(&setup).await;

        let host = &setup.keeper.host;
        host.move_main(&Revision(setup.first.clone())).unwrap();
        let mut files = case("allowed-alone");
        files.extend(resized("2"));
        let bad = push_as(&setup, &files, "The same, and a resize", "mallory");
        refused_and_decided(&setup, &bad, &good).await;
        match way_on {
            "revert" => {
                answer(&setup, &bad, "revert");
                let status = setup.keeper.tick().await;
                assert!(matches!(status, Status::Opened { .. }), "{status:?}");
                let status = setup.keeper.tick().await;
                assert!(matches!(status, Status::Merged { .. }), "{status:?}");
            }
            "fix" => drop(push_as(&setup, &resized("3"), "Resize", "alice")),
            _ => drop(push_as(
                &setup,
                &as_it_was(&[NOTES]),
                "Put it back",
                "carol",
            )),
        }
        applies_main(&setup).await;
    }
}

/// Main is moved back to a commit from before the one the cluster runs: who
/// brought it then, Tenir or the team, does not move main back to it.
#[tokio::test]
async fn main_moved_back_is_nobody_s_doing() {
    let setup = setup();
    let tenirs = merge(&setup, "tenir/patch", case("allowed-alone"), "tenir[bot]").await;
    let bobs = push_as(&setup, &resized("2"), "Resize", "bob");
    let good = push_as(&setup, &resized("3"), "Resize", "alice");
    applies_main(&setup).await;
    for back in [tenirs, bobs] {
        let host = &setup.keeper.host;
        host.move_main(&Revision(back.clone())).unwrap();
        refused_and_decided(&setup, &back, &good).await;
    }
}

/// Tenir's decision was made on the refused commit. Merged after main was
/// moved back from there, it brings that commit back, and not as Tenir's.
#[tokio::test]
async fn a_pull_request_brings_back_nothing_that_main_lost() {
    let setup = setup();
    let bad = push_as(&setup, &resized("2"), "Resize", "mallory");
    let status = setup.keeper.tick().await;
    let Status::Opened { change, .. } = status else {
        panic!("no decision opened: {status:?}");
    };
    let host = &setup.keeper.host;
    host.move_main(&Revision(setup.first.clone())).unwrap();
    let number = change;
    let branch = String::new();
    host.merge(&ChangeRef { number, branch }).await.unwrap();
    let merged = head(&setup.bare);
    assert_ne!(merged, bad);
    for _ in 0..4 {
        setup.keeper.tick().await;
        assert_eq!(setup.argo.applies("tenir-apps"), setup.first);
    }
}

/// A pull request that Tenir opened with a resize of its own, and each push
/// onto it since, merged by hand.
async fn merged_with_pushes(setup: &Setup, pushes: &[(&str, &str)], approved_by: &str) -> String {
    let host = &setup.keeper.host;
    let change = NewChange {
        branch: "tenir/resize".into(),
        title: "Resize".into(),
        body: String::new(),
        files: resized("2"),
    };
    let change = host.open_change_as(change, "tenir[bot]").unwrap();
    for (cpu, login) in pushes {
        host.push_to_change_as(&change, resized(cpu), login)
            .unwrap();
    }
    if !approved_by.is_empty() {
        host.approve(&change, approved_by).unwrap();
    }
    host.merge(&change).await.unwrap();
    head(&setup.bare)
}

/// What someone pushed onto Tenir's own pull request is not Tenir's: merged
/// all the same, it is not applied.
#[tokio::test]
async fn a_push_onto_tenir_s_pull_request_by_someone_off_the_team_is_not_applied() {
    for pushes in [
        &[("3", "mallory")][..],
        &[("3", "mallory"), ("2", "tenir[bot]")],
        &[("3", "alice"), ("2", "mallory")],
    ] {
        let setup = setup();
        let bad = merged_with_pushes(&setup, pushes, "").await;
        refused_and_decided(&setup, &bad, &setup.first).await;
    }
}

#[tokio::test]
async fn tenir_s_pull_request_is_applied_with_its_own_pushes_the_team_s_or_an_approval() {
    for (pushes, approved_by) in [
        (&[("3", "tenir[bot]"), ("1500m", "tenir[bot]")][..], ""),
        (&[("3", "alice")], ""),
        (&[("3", "mallory")], "bob"),
    ] {
        let setup = setup();
        merged_with_pushes(&setup, pushes, approved_by).await;
        applies_main(&setup).await;
    }
}
