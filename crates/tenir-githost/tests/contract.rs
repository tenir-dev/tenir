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

use std::collections::BTreeMap;

use tempfile::TempDir;
use tenir_githost::github::{App, Config, GitHub};
use tenir_githost::repo::Identity;
use tenir_githost::{Error, Gate, GitHost, NewChange, State};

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
        identity: Identity {
            name: "tenir[bot]".into(),
            email: "tenir@users.noreply.github.com".into(),
        },
        check: "tenir/verify".into(),
        check_app: var("TENIR_CONTRACT_VERIFY_APP_ID")?.parse().ok()?,
        workflow: "tenir-verify.yml".into(),
    }))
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
    let head = host.head().await.expect("the main branch");
    let branch = format!("tenir/contract-{}", &head.0[..12]);
    let opened = host
        .open_change(NewChange {
            branch: branch.clone(),
            title: "Contract test of Tenir's GitHub host".into(),
            body: "Opened and closed by crates/tenir-githost/tests/contract.rs.".into(),
            files: BTreeMap::from([(
                format!("contract/{branch}.txt"),
                Some(b"contract\n".to_vec()),
            )]),
        })
        .await
        .expect("a pull request");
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
}
