// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The GitHub host against real GitHub, on request: the throwaway record
//! repository and Tenir's apps. Ignored unless asked for, and it needs every
//! one of these:
//!
//! - `TENIR_CONTRACT_REPOSITORY`: `owner/name`, such as `acme/record`
//! - `TENIR_CONTRACT_APP_ID` and `TENIR_CONTRACT_INSTALLATION`
//! - `TENIR_CONTRACT_KEY_FILE`: the app's private key, read from disk
//! - `TENIR_CONTRACT_VERIFY_APP_ID`: the id of the tenir-verify app, whose
//!   check alone counts
//!
//! The cases are the local host's: open, read, comment, refuse to merge
//! before the gate passes, close.
//!
//! Each run opens its pull request from a branch of its own,
//! `tenir/contract-<first 12 characters of main>-<8 random hex digits>`, so a
//! run again on a `main` that has not moved does not meet an earlier run's
//! branch. It deletes that branch once it has closed the pull request, and on
//! the way out when a case fails; GitHub closes a pull request still open from
//! it. A branch of that name that is there before the run opens anything is
//! not this run's: the run stops and leaves it, and it never deletes another
//! `tenir/contract-` branch. Only a run that is killed leaves its branch, which
//! stops no later run. The tests that are not ignored check this on the local
//! host.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;

use ring::rand::{SecureRandom, SystemRandom};
use tempfile::TempDir;
use tenir_githost::github::{App, Config, GitHub};
use tenir_githost::local::LocalHost;
use tenir_githost::repo::Identity;
use tenir_githost::{ChangeRef, Error, Gate, GitHost, NewChange, Revision, State};

fn configured(dir: &TempDir) -> Option<GitHub> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let repository = var("TENIR_CONTRACT_REPOSITORY")?;
    let (owner, repo) = repository.split_once('/')?;
    let key = std::fs::read_to_string(var("TENIR_CONTRACT_KEY_FILE")?).ok()?;
    Some(GitHub::new(Config {
        api: "https://api.github.com".into(),
        remote: format!("https://github.com/{repository}.git"),
        owner: owner.into(),
        repo: repo.into(),
        app: App {
            id: var("TENIR_CONTRACT_APP_ID")?,
            installation: var("TENIR_CONTRACT_INSTALLATION")?.parse().ok()?,
            private_key_pem: key,
        },
        workdir: dir.path().join("work"),
        identity: identity(),
        check: "tenir/verify".into(),
        check_app: var("TENIR_CONTRACT_VERIFY_APP_ID")?.parse().ok()?,
        workflow: "tenir-verify.yml".into(),
    }))
}

fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@users.noreply.github.com".into(),
    }
}

/// A run's branch: the first 12 characters of `main` when it began, and 8
/// random hex digits of its own.
fn branch_of_a_run(head: &Revision) -> String {
    let mut run = [0u8; 4];
    SystemRandom::new()
        .fill(&mut run)
        .expect("random bytes for the branch");
    let run: String = run.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("tenir/contract-{}-{run}", &head.0[..12])
}

/// Runs `cases` on a branch of their own on `host`, then deletes that branch,
/// whether they passed or failed, and only that one. `cases` get the branch,
/// open their pull request from it, and give back its number once they have
/// closed it. A failed case fails the run after the branch is deleted.
async fn on_a_branch_of_its_own<H, C, F>(host: Arc<H>, cases: C)
where
    H: GitHost + Send + Sync + 'static,
    C: FnOnce(Arc<H>, String) -> F,
    F: Future<Output = u64> + Send + 'static,
{
    let head = host.head().await.expect("the main branch");
    let branch = branch_of_a_run(&head);
    assert!(
        !host.has_branch(&branch).await.expect("the host's branches"),
        "{branch} is there already, so it is not this run's: left as it is"
    );
    // A task of their own, so that a case that fails comes back here as an
    // error rather than unwinding past the deletion.
    let ran = tokio::spawn(cases(Arc::clone(&host), branch.clone())).await;
    let deleted = match host.has_branch(&branch).await {
        // Nothing was pushed: the cases stopped before.
        Ok(false) => Ok(false),
        Ok(true) | Err(_) => host.delete_branch(&branch).await.map(|()| true),
    };
    match ran {
        Ok(number) => {
            deleted.expect("this run's branch deleted");
            assert!(
                !host.has_branch(&branch).await.expect("the host's branches"),
                "{branch} is still there after its deletion"
            );
            println!("closed pull request #{number} and deleted its branch {branch}");
        }
        Err(failed) => {
            match deleted {
                Ok(true) => eprintln!("deleted this run's branch {branch} after a case failed"),
                Ok(false) => {}
                Err(error) => eprintln!("this run's branch {branch} is left: {error}"),
            }
            match failed.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(failed) => panic!("the cases did not finish: {failed}"),
            }
        }
    }
}

/// Opens the contract's pull request from `branch`.
async fn open(host: &impl GitHost, branch: &str) -> ChangeRef {
    host.open_change(NewChange {
        branch: branch.into(),
        title: "Contract test of Tenir's GitHub host".into(),
        body: "Opened and closed by crates/tenir-githost/tests/contract.rs.".into(),
        files: BTreeMap::from([(
            format!("contract/{branch}.txt"),
            Some(b"contract\n".to_vec()),
        )]),
    })
    .await
    .expect("a pull request")
}

#[ignore = "live: needs the gate's GitHub app and a record repository (docs/guides/gate-setup.md), named by TENIR_CONTRACT_*"]
#[tokio::test]
async fn the_github_host_against_github() {
    let dir = TempDir::new().unwrap();
    let Some(host) = configured(&dir) else {
        panic!(
            "TENIR_CONTRACT_* is not set: it needs the gate's GitHub app and a record repository (docs/guides/gate-setup.md)"
        );
    };
    on_a_branch_of_its_own(Arc::new(host), |host, branch| async move {
        let opened = open(&*host, &branch).await;
        let status = host.change(&opened).await.expect("its status");
        assert_eq!(status.state, State::Open);
        assert_ne!(status.gate, Gate::Passed, "nothing has checked it yet");
        host.comment(&opened, "The contract test comments.")
            .await
            .expect("a comment");
        let refused = host.merge(&opened).await.unwrap_err();
        assert!(matches!(refused, Error::NotMergeable { .. }), "{refused}");
        host.close_change(&opened).await.expect("closed");
        assert_eq!(
            host.change(&opened).await.expect("its status").state,
            State::Closed
        );
        opened.number
    })
    .await;
}

/// A local host whose gate never passes, as nothing checks the contract's
/// pull request on GitHub either.
fn local(dir: &TempDir) -> Arc<LocalHost> {
    let files = BTreeMap::from([(
        "charter/lab.yaml".to_owned(),
        Some(b"kind: Charter\n".to_vec()),
    )]);
    let host = LocalHost::create(
        dir.path(),
        &files,
        "tenir[bot]",
        identity(),
        Box::new(|_| Gate::Pending),
    )
    .expect("a local host");
    Arc::new(host)
}

/// Those of `among` that the host has.
async fn branches_there(host: &LocalHost, among: &[&str]) -> Vec<String> {
    let mut there = Vec::new();
    for branch in among {
        if host.has_branch(branch).await.expect("its branches") {
            there.push((*branch).to_owned());
        }
    }
    there
}

#[test]
fn every_run_has_a_branch_of_its_own() {
    let head = Revision("7452ce0a1b2c3d4e5f60718293a4b5c6d7e8f901".into());
    let first = branch_of_a_run(&head);
    let second = branch_of_a_run(&head);
    assert_ne!(first, second);
    for branch in [&first, &second] {
        let run = branch
            .strip_prefix("tenir/contract-7452ce0a1b2c-")
            .unwrap_or_else(|| panic!("{branch} names main's first 12 characters"));
        assert_eq!(run.len(), 8, "{branch}");
        assert!(run.chars().all(|c| c.is_ascii_hexdigit()), "{branch}");
    }
}

#[tokio::test]
async fn a_run_deletes_its_branch_once_it_has_closed_its_pull_request() {
    let dir = TempDir::new().unwrap();
    let host = local(&dir);
    let earlier = "tenir/contract-0123456789ab-00000000";
    open(&*host, earlier).await;
    let made = Arc::new(std::sync::Mutex::new(String::new()));
    on_a_branch_of_its_own(Arc::clone(&host), {
        let made = Arc::clone(&made);
        move |host, branch| async move {
            let opened = open(&*host, &branch).await;
            host.close_change(&opened).await.expect("closed");
            assert!(host.has_branch(&branch).await.expect("its branches"));
            *made.lock().unwrap() = branch;
            opened.number
        }
    })
    .await;
    let made = made.lock().unwrap().clone();
    assert!(made.starts_with("tenir/contract-"), "{made}");
    assert_eq!(
        branches_there(&host, &[earlier, &made]).await,
        [earlier],
        "an earlier run's branch stays"
    );
}

#[tokio::test]
async fn a_run_deletes_its_branch_when_a_case_fails() {
    let dir = TempDir::new().unwrap();
    let host = local(&dir);
    let earlier = "tenir/contract-0123456789ab-00000000";
    open(&*host, earlier).await;
    let made = Arc::new(std::sync::Mutex::new(String::new()));
    let run = tokio::spawn(on_a_branch_of_its_own(Arc::clone(&host), {
        let made = Arc::clone(&made);
        move |host, branch| async move {
            *made.lock().unwrap() = branch.clone();
            open(&*host, &branch).await;
            assert!(host.has_branch(&branch).await.expect("its branches"));
            panic!("a case fails with its pull request open");
        }
    }))
    .await;
    let panic = run.expect_err("the run fails").into_panic();
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"a case fails with its pull request open"),
        "the case's own failure"
    );
    let made = made.lock().unwrap().clone();
    assert!(made.starts_with("tenir/contract-"), "{made}");
    assert_eq!(
        branches_there(&host, &[earlier, &made]).await,
        [earlier],
        "an earlier run's branch stays"
    );
}
