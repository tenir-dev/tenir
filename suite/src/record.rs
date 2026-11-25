// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The record the suite works on: the local Git host, with its bare
//! repository on disk and the gate as `tenir verify` runs it, connected to
//! the Git server in the cluster that Argo CD reads. The suite brings that
//! server up to date after every merge.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, bail};
use tempfile::TempDir;
use tenir_githost::local::{GateFn, LocalHost};
use tenir_githost::repo::Identity;
use tenir_githost::{Files, Gate};

use crate::cluster::Cluster;

/// Where Argo CD reads the record, in the cluster.
pub const IN_CLUSTER_URL: &str = "http://git-server.tenir-suite.svc.cluster.local:23232/record.git";

pub struct Record {
    pub host: LocalHost,
    pub dir: TempDir,
}

pub fn identity() -> Identity {
    Identity {
        name: "tenir[bot]".into(),
        email: "tenir@example.test".into(),
    }
}

fn git(dir: &Path, args: &[&str], env: &[(&str, String)]) -> anyhow::Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .output()
        .with_context(|| format!("git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The gate as `tenir verify` runs it: it passes when every change is
/// allowed, waits while changes need approvals, and fails otherwise.
pub fn gate() -> Box<GateFn> {
    Box::new(|input| {
        let packs = match crate::packs::index() {
            Ok(packs) => packs,
            Err(errors) => {
                return Gate::Failed {
                    summary: format!("the packs do not load: {errors:?}"),
                };
            }
        };
        let asked = tenir_packs::gate::Asked {
            actor: input.actor,
            pushers: Some(input.pushers),
            approvals: input.approvals,
            now: tenir_record::values::Timestamp::now(),
        };
        let judged = tenir_packs::gate::judge(
            input.repository,
            &input.base.0,
            &input.head.0,
            asked,
            &packs,
            &|_, _| Vec::new(),
        );
        match judged.as_ref().map(tenir_packs::gate::said) {
            Ok(tenir_packs::gate::Said::Passed) => Gate::Passed,
            Ok(tenir_packs::gate::Said::Waiting) => Gate::Pending,
            Ok(tenir_packs::gate::Said::Failed(summary)) => Gate::Failed { summary },
            Err(summary) => Gate::Failed {
                summary: summary.clone(),
            },
        }
    })
}

impl Record {
    pub fn create(files: &Files) -> anyhow::Result<Self> {
        let dir = TempDir::new()?;
        let host = LocalHost::create(dir.path(), files, "tenir[bot]", identity(), gate())?;
        Ok(Self { host, dir })
    }

    pub fn head(&self) -> anyhow::Result<String> {
        git(self.host.repository(), &["rev-parse", "main"], &[])
    }

    /// Commits straight to main, as ops would by hand, outside the gate.
    pub fn commit(&self, files: &Files, message: &str) -> anyhow::Result<String> {
        commit(self.host.repository(), files, message)
    }

    /// Pushes main to the Git server in the cluster, and returns its revision.
    pub fn publish(&self, cluster: &Cluster) -> anyhow::Result<String> {
        publish(self.host.repository(), cluster)?;
        self.head()
    }
}

/// Pushes a bare repository's main to the Git server in the cluster.
pub fn publish(bare: &Path, cluster: &Cluster) -> anyhow::Result<()> {
    let forward = cluster.port_forward("tenir-suite", "svc/git-server", 23231)?;
    let key = cluster.work.join("git-admin");
    let ssh = format!(
        "ssh -i {} -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR",
        key.display()
    );
    let url = format!("ssh://git@127.0.0.1:{}/record.git", forward.port);
    git(
        bare,
        &["push", "-q", "--force", &url, "main:main"],
        &[("GIT_SSH_COMMAND", ssh)],
    )?;
    Ok(())
}

/// Commits straight to a bare repository's main, as ops would by hand.
pub fn commit(bare: &Path, files: &Files, message: &str) -> anyhow::Result<String> {
    let clone = TempDir::new()?;
    let bare_path = bare.display().to_string();
    let work = clone.path().join("work");
    git(clone.path(), &["clone", "-q", &bare_path, "work"], &[])?;
    for (path, bytes) in files {
        let file = work.join(path);
        match bytes {
            Some(bytes) => {
                if let Some(dir) = file.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&file, bytes)?;
            }
            None => {
                let _ = std::fs::remove_file(&file);
            }
        }
    }
    let who = [
        ("GIT_AUTHOR_NAME", "Tenir suite".to_owned()),
        ("GIT_AUTHOR_EMAIL", "suite@example.test".to_owned()),
        ("GIT_COMMITTER_NAME", "Tenir suite".to_owned()),
        ("GIT_COMMITTER_EMAIL", "suite@example.test".to_owned()),
    ];
    git(&work, &["add", "-A"], &[])?;
    git(&work, &["commit", "-q", "-m", message], &who)?;
    git(&work, &["push", "-q", "origin", "HEAD:main"], &[])?;
    git(bare, &["rev-parse", "main"], &[])
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tenir_githost::local::GateInput;
    use tenir_githost::{Gate, Revision};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn copy_tree(from: &Path, to: &Path) {
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                std::fs::create_dir_all(&target).unwrap();
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::write(target, std::fs::read(entry.path()).unwrap()).unwrap();
            }
        }
    }

    /// The suite's gate is `tenir verify`'s: a placement of what was not
    /// accepted fails through it, whoever approves.
    #[test]
    fn the_suite_s_gate_refuses_a_placement_of_what_was_not_accepted() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        copy_tree(&fixtures.join("records/trees/built"), root);
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "base"]);
        let base = git(root, &["rev-parse", "HEAD"]);
        copy_tree(
            &fixtures.join("gate/places-what-was-not-accepted/head"),
            root,
        );
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "head"]);
        let head = git(root, &["rev-parse", "HEAD"]);
        let gate = super::gate();
        let found = gate(&GateInput {
            repository: root,
            base: &Revision(base),
            head: &Revision(head),
            actor: "tenir[bot]",
            pushers: &["tenir[bot]".to_owned()],
            approvals: &["avery".to_owned()],
            paths: &[],
        });
        let Gate::Failed { summary } = found else {
            panic!("the placement passed the suite's gate: {found:?}");
        };
        assert!(
            summary.contains("which is not accepted") || summary.contains("than its accepted file"),
            "{summary}"
        );
    }
}
