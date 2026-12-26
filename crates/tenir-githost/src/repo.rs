// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Repository work through the `git` binary: clone, fetch, branch, commit
//! and push, in a working copy of the record. Every call names the identity
//! it commits as, so no Git configuration of the machine is used.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Error, Files, Revision};

/// Who commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

/// A working copy of the record repository.
#[derive(Clone)]
pub struct Workdir {
    dir: PathBuf,
    identity: Identity,
    /// An HTTP header for the remote, such as a token, given on each call
    /// and never written to Git's configuration.
    header: Option<String>,
}

impl std::fmt::Debug for Workdir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workdir")
            .field("dir", &self.dir)
            .field("identity", &self.identity)
            .field("header", &self.header.as_ref().map(|_| "(set)"))
            .finish()
    }
}

impl Workdir {
    /// Clones `remote` into `dir`, which must not exist yet.
    pub fn clone(remote: &str, dir: &Path, identity: Identity) -> Result<Self, Error> {
        Self::clone_with(remote, dir, identity, None)
    }

    /// Clones with an HTTP header for the remote.
    pub fn clone_with(
        remote: &str,
        dir: &Path,
        identity: Identity,
        header: Option<String>,
    ) -> Result<Self, Error> {
        let parent = dir.parent().unwrap_or(Path::new("."));
        let target = dir.display().to_string();
        run_with(
            parent,
            &["clone", "-q", remote, &target],
            &header_env(header.as_deref()),
        )?;
        Ok(Self {
            dir: dir.to_owned(),
            identity,
            header,
        })
    }

    /// A working copy that exists already.
    pub fn open(dir: &Path, identity: Identity) -> Self {
        Self {
            dir: dir.to_owned(),
            identity,
            header: None,
        }
    }

    /// The same working copy, with an HTTP header for the remote.
    pub fn with_header(mut self, header: Option<String>) -> Self {
        self.header = header;
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn fetch(&self) -> Result<(), Error> {
        self.git(&["fetch", "-q", "--prune", "origin"]).map(drop)
    }

    /// Fetches the last head of pull request `number`, which GitHub keeps when
    /// its branch is gone.
    pub fn fetch_pull(&self, number: u64) -> Result<(), Error> {
        let head = format!("refs/pull/{number}/head");
        self.git(&["fetch", "-q", "origin", &head]).map(drop)
    }

    /// Starts `branch` at the remote's `from`, replacing any local branch of that name.
    pub fn branch_from(&self, branch: &str, from: &str) -> Result<(), Error> {
        self.git(&["checkout", "-q", "-B", branch, &format!("origin/{from}")])
            .map(drop)
    }

    /// Checks out the remote's `branch`.
    pub fn checkout(&self, branch: &str) -> Result<(), Error> {
        self.branch_from(branch, branch)
    }

    /// Writes and deletes files, and commits them. Returns the new commit.
    pub fn commit(&self, files: &Files, message: &str) -> Result<Revision, Error> {
        self.stage(files)?;
        self.git(&["commit", "-q", "--allow-empty", "-m", message])?;
        self.rev_parse("HEAD")
    }

    /// Writes and deletes files, and commits them when that changes the
    /// branch. Returns the new commit, or `None` when the files were already
    /// as given: a commit that changes nothing would run the gate again.
    pub fn commit_changes(&self, files: &Files, message: &str) -> Result<Option<Revision>, Error> {
        self.stage(files)?;
        if self
            .git(&["diff", "--cached", "--name-only"])?
            .trim()
            .is_empty()
        {
            return Ok(None);
        }
        self.git(&["commit", "-q", "-m", message])?;
        self.rev_parse("HEAD").map(Some)
    }

    fn stage(&self, files: &Files) -> Result<(), Error> {
        for (path, contents) in files {
            let file = self.dir.join(path);
            match contents {
                Some(bytes) => {
                    if let Some(parent) = file.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&file, bytes)?;
                    self.git(&["add", "--", path])?;
                }
                None => {
                    if file.exists() {
                        self.git(&["rm", "-q", "--", path])?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Merges `branch` into the current branch with a merge commit. A merge
    /// that stops on a conflict is aborted, so the checkout is left as it
    /// was, and the error says it was a conflict.
    pub fn merge(&self, branch: &str, message: &str) -> Result<Revision, Error> {
        let merged = self.git(&[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            message,
            &format!("origin/{branch}"),
        ]);
        if let Err(e) = merged {
            let conflict = self
                .git(&["rev-parse", "-q", "--verify", "MERGE_HEAD"])
                .is_ok();
            let _ = self.git(&["merge", "--abort"]);
            return Err(if conflict {
                Error::Conflict(branch.to_owned())
            } else {
                e
            });
        }
        self.rev_parse("HEAD")
    }

    pub fn push(&self, branch: &str) -> Result<(), Error> {
        self.git(&["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")])
            .map(drop)
    }
    /// Pushes HEAD to `branch` in place of what it had, only while the
    /// remote's `branch` is still at `expected`.
    pub fn push_replacing(&self, branch: &str, expected: &Revision) -> Result<(), Error> {
        self.git(&[
            "push",
            "-q",
            &format!("--force-with-lease=refs/heads/{branch}:{}", expected.0),
            "origin",
            &format!("HEAD:refs/heads/{branch}"),
        ])
        .map(drop)
    }

    /// Whether the remote has `branch`.
    pub fn remote_has(&self, branch: &str) -> Result<bool, Error> {
        let out = self.git(&[
            "ls-remote",
            "--heads",
            "origin",
            &format!("refs/heads/{branch}"),
        ])?;
        Ok(!out.trim().is_empty())
    }

    /// Deletes `branch` on the remote.
    pub fn delete_remote(&self, branch: &str) -> Result<(), Error> {
        self.git(&[
            "push",
            "-q",
            "origin",
            "--delete",
            &format!("refs/heads/{branch}"),
        ])
        .map(drop)
    }

    pub fn rev_parse(&self, what: &str) -> Result<Revision, Error> {
        Ok(Revision(self.git(&["rev-parse", what])?.trim().to_owned()))
    }

    /// The paths that differ between two revisions.
    pub fn changed_paths(&self, base: &str, head: &str) -> Result<Vec<String>, Error> {
        let out = self.git(&["diff", "--name-only", &format!("{base}...{head}")])?;
        Ok(out.lines().map(str::to_owned).collect())
    }

    fn git(&self, args: &[&str]) -> Result<String, Error> {
        let mut all = vec![
            "-c".to_owned(),
            format!("user.name={}", self.identity.name),
            "-c".to_owned(),
            format!("user.email={}", self.identity.email),
            "-c".to_owned(),
            "commit.gpgsign=false".to_owned(),
        ];
        all.extend(args.iter().map(|a| (*a).to_owned()));
        let refs: Vec<&str> = all.iter().map(String::as_str).collect();
        run_with(&self.dir, &refs, &header_env(self.header.as_deref()))
    }
}

/// The remote's HTTP header, given to git through its environment and never
/// as an argument: an argument shows in the list of processes and in an
/// error, and the header holds a token.
fn header_env(header: Option<&str>) -> Vec<(&'static str, String)> {
    match header {
        Some(header) => vec![
            ("GIT_CONFIG_COUNT", "1".to_owned()),
            ("GIT_CONFIG_KEY_0", "http.extraHeader".to_owned()),
            ("GIT_CONFIG_VALUE_0", header.to_owned()),
        ],
        None => Vec::new(),
    }
}

/// Runs git in `dir` and returns its standard output.
pub fn run(dir: &Path, args: &[&str]) -> Result<String, Error> {
    run_with(dir, args, &[])
}

/// Runs git in `dir` with more of its environment. An error names the git
/// subcommand and never its arguments, which may hold what a caller passed.
fn run_with(dir: &Path, args: &[&str], env: &[(&str, String)]) -> Result<String, Error> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        // A remote that stalls ends the transfer, not the keeper: under
        // 1 kB/s for a minute is an error.
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1000")
        .env("GIT_HTTP_LOW_SPEED_TIME", "60")
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .output()?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(Error::Git {
            args: subcommand(args).to_owned(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// The tree that `ours` and `theirs`, commits of the repository in `dir`, merge
/// into, or nothing where they conflict. It changes no branch and no file.
pub fn merged(dir: &Path, ours: &str, theirs: &str) -> Result<Option<Revision>, Error> {
    let output = Command::new("git")
        .args(["merge-tree", "--write-tree", "--name-only", ours, theirs])
        .current_dir(dir)
        .output()?;
    let said = String::from_utf8_lossy(&output.stdout);
    match output.status.code() {
        Some(0) => Ok(Some(Revision(said.trim().to_owned()))),
        // Git writes a tree for a conflict too, and says nothing here of a
        // commit that it does not have.
        Some(1) if !said.trim().is_empty() => Ok(None),
        _ => Err(Error::Git {
            args: "merge-tree".to_owned(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
    }
}

/// The git subcommand among its arguments: the first that is not an option
/// before it, nor the value of `-c` or `-C`.
fn subcommand<'a>(args: &[&'a str]) -> &'a str {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match *arg {
            "-c" | "-C" => {
                rest.next();
            }
            option if option.starts_with('-') => {}
            command => return command,
        }
    }
    "git"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_reads_the_header_from_its_environment() {
        let dir = tempfile::TempDir::new().unwrap();
        let header = "Authorization: Basic dGVzdA==";
        let seen = run_with(
            dir.path(),
            &["config", "--get", "http.extraHeader"],
            &header_env(Some(header)),
        )
        .unwrap();
        assert_eq!(seen.trim(), header);
    }

    #[test]
    fn the_subcommand_is_found_past_the_options() {
        assert_eq!(
            subcommand(&["-c", "user.name=a b", "-C", "/x", "fetch", "-q"]),
            "fetch"
        );
        assert_eq!(subcommand(&["--no-pager", "push", "origin"]), "push");
        assert_eq!(subcommand(&["-c", "a=b"]), "git");
    }
}
