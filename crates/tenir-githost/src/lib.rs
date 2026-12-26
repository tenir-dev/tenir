// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Git host, as the keeper uses it: the record's head, pull requests,
//! the gate's result and the approvals on them, merging, comments. Two
//! hosts: GitHub, and a local one for the suite.

pub mod drafted;
mod gate_look;
pub mod gate_run;
pub mod github;
pub mod local;
pub mod patience;
mod person_branch;
pub mod repo;

use std::collections::BTreeMap;
use std::future::Future;

use serde::{Deserialize, Serialize};
use tenir_record::RecordPath;
use tenir_record::values::Timestamp;

/// The most characters a comment holds: GitHub refuses a longer body.
pub const COMMENT_CHARS_MAX: usize = 65_536;

/// A commit of the record repository, in full.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Revision(pub String);

/// The files a change writes, by path; `None` deletes the file.
pub type Files = BTreeMap<String, Option<Vec<u8>>>;

/// A change to open: a branch from the main branch, one commit, a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChange {
    pub branch: String,
    pub title: String,
    pub body: String,
    pub files: Files,
}

/// A comment on a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    /// The login of who wrote the body as it stands: the comment's author
    /// while nobody else edited it, and its last editor once someone did.
    /// Anyone who may write to a repository may edit any comment on it,
    /// Tenir's own included, and the comment keeps its author, so a comment
    /// counts as its author's only while its author wrote it last. Empty
    /// when the host cannot name that account, as for one that is gone: it
    /// matches nobody.
    pub author: String,
    pub body: String,
    /// Who posted it, when somebody else wrote the body as it stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posted_by: Option<String>,
}

impl Comment {
    /// A comment that nobody but its author wrote.
    pub fn new(author: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            author: author.into(),
            body: body.into(),
            posted_by: None,
        }
    }

    /// Whether `login` posted it and somebody else edited it since.
    pub fn is_edited_of(&self, login: &str) -> bool {
        self.posted_by
            .as_deref()
            .is_some_and(|by| by.eq_ignore_ascii_case(login))
    }
}

/// An open or closed pull request.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ChangeRef {
    pub number: u64,
    pub branch: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Open,
    Merged,
    /// Closed without a merge: declined.
    Closed,
}

/// The gate's result on a change's head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "result")]
pub enum Gate {
    Pending,
    Passed,
    Failed { summary: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeStatus {
    pub change: ChangeRef,
    pub title: String,
    /// The login that opened it.
    pub author: String,
    pub state: State,
    pub head: Revision,
    /// The main branch's head as the change was opened or last pushed to;
    /// empty when the host does not say. What main was then, main may no
    /// longer hold.
    #[serde(default)]
    pub base: Revision,
    pub gate: Gate,
    /// The logins that approved the change's head.
    pub approvals: Vec<String>,
    /// The paths the change touches. A file that moved is under its new one.
    pub paths: Vec<String>,
    /// Where the files that moved were.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved_from: Vec<String>,
    /// When it was merged: when its change reached the main branch. Only a
    /// merged change has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<Timestamp>,
}

/// A pull request that was closed without a merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declined {
    pub change: ChangeRef,
    /// The login that opened it.
    pub author: String,
    /// Its last head. The host's copy on disk has it, though the branch may be
    /// gone or have another pull request by now.
    pub head: Revision,
}

/// The files that a pull request changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changed {
    /// Their paths. A file that moved is under its new one.
    pub paths: Vec<String>,
    /// Where the files that moved were.
    pub moved_from: Vec<String>,
}

impl Changed {
    /// The folder of every workload that a pull request touches, the one that
    /// a file moved out of too.
    pub fn folders(&self) -> std::collections::BTreeSet<String> {
        drafted::folders(self.paths.iter().chain(&self.moved_from))
    }
}

impl ChangeStatus {
    /// The folder of every workload that the change touches, as
    /// [`Changed::folders`].
    pub fn folders(&self) -> std::collections::BTreeSet<String> {
        drafted::folders(self.paths.iter().chain(&self.moved_from))
    }
}

/// Who brought a commit onto the main branch, as the gate judges a change by:
/// the pull request merged as that commit, or the push that made it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Brought {
    /// The login of the pull request's author, or of who pushed the commit.
    pub actor: String,
    /// The logins that pushed to the pull request, or `None` when the host
    /// cannot say, as for a pull request from a fork.
    pub pushers: Option<Vec<String>>,
    /// The logins whose latest review approved the pull request's head.
    pub approvals: Vec<String>,
    /// When the commit reached the main branch.
    pub at: Option<Timestamp>,
    /// The pull request, when one was merged as the commit.
    pub change: Option<u64>,
    /// The commit that main was at until then, where the host says it: a
    /// push, or a merge that keeps a pull request's commits apart, brings
    /// every commit since at once, and the host names nobody for those.
    #[serde(default)]
    pub from: Option<String>,
    /// The commit of main that the pull request was made on, as it was last
    /// pushed. What main no longer holds of it, the merge brings back, and
    /// that is not the pull request's.
    #[serde(default)]
    pub made_on: Option<String>,
}

impl Brought {
    /// Whether the host named a person or an app that brought the commit.
    pub fn names_someone(&self) -> bool {
        !self.actor.is_empty()
    }

    /// Whether the host said all the gate judges by. A fork's pull request
    /// never does, since its pushes are not in the host's activity.
    pub fn is_complete(&self) -> bool {
        self.names_someone() && self.pushers.is_some() && self.at.is_some()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `args` is the git subcommand alone, never its arguments.
    #[error("git {args}: {message}")]
    Git { args: String, message: String },
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("pull request #{0} does not exist")]
    NoSuchChange(u64),
    #[error("pull request #{number} cannot be merged: {why}")]
    NotMergeable { number: u64, why: String },
    /// Nothing is wrong with it: it merges once the gate has judged it, and
    /// until then it waits.
    #[error("pull request #{number} is not merged yet: {why}")]
    Waits { number: u64, why: String },
    #[error("{0}")]
    Host(String),
    /// A call to GitHub that failed, in words, and whether the same call may
    /// be answered the next time.
    #[error("{why}")]
    GitHub { why: String, again: bool },
    /// A merge of the branch named that stopped on a conflict, and was
    /// aborted.
    #[error("{0} cannot be merged without a conflict")]
    Conflict(String),
    /// What a person asks for is open already, from the same branch: nothing
    /// was opened beside it.
    #[error("{0}")]
    AlreadyOpen(Box<AlreadyOpen>),
    /// The branch holds commits that no pull request has, and that are not
    /// what the person asks for now: it was left as it is.
    #[error(
        "the branch {branch} holds commits that are in no pull request, so it was left as it is{}. Open a pull request from it, or rename or delete it, then ask again",
        .url.as_ref().map(|url| format!(" ({url})")).unwrap_or_default()
    )]
    HoldsWork { branch: String, url: Option<String> },
}

/// The open pull request that a person's request meets on its own branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlreadyOpen {
    pub number: u64,
    /// Where to see it, on GitHub.
    pub url: Option<String>,
    pub title: String,
    pub author: String,
    pub head: Revision,
    /// What the files that the request writes are at its head, as far as
    /// they could be read.
    pub files: Files,
}

impl std::fmt::Display for AlreadyOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}, {}, is open already", self.number, self.title)?;
        match &self.url {
            Some(url) => write!(f, ": {url}"),
            None => Ok(()),
        }
    }
}

pub trait GitHost {
    /// The main branch's head.
    fn head(&self) -> impl Future<Output = Result<Revision, Error>> + Send;
    /// Opens a pull request from a new branch with one commit.
    fn open_change(
        &self,
        change: NewChange,
    ) -> impl Future<Output = Result<ChangeRef, Error>> + Send;
    /// Adds a commit to a pull request's branch, unless the branch holds the
    /// files as given already.
    fn push_to_change(
        &self,
        change: &ChangeRef,
        files: Files,
    ) -> impl Future<Output = Result<(), Error>> + Send;
    /// Builds a pull request's branch again as one commit of `change`'s
    /// files on main's head, in place of what the branch had at `head`, and
    /// gives the pull request `change`'s title and body. An approval was of
    /// the head it saw, so none counts for the new one. A branch that is no
    /// longer at `head` is not replaced. An empty body leaves the one that is
    /// there.
    fn rebuild_change(
        &self,
        on: &ChangeRef,
        head: &Revision,
        change: NewChange,
    ) -> impl Future<Output = Result<(), Error>> + Send;
    /// Whether main has a commit that `head` lacks: main moved past the
    /// pull request whose branch is at `head`.
    fn behind(&self, head: &Revision) -> impl Future<Output = Result<bool, Error>> + Send;
    /// Whether main holds the commit that `change` was made on: the merge
    /// base of its head and of main as it was then. `Some(false)` after main
    /// was moved back past that commit, or replaced; `None` when the host
    /// cannot say, as for a commit it no longer knows.
    fn made_on_main(
        &self,
        change: &ChangeStatus,
    ) -> impl Future<Output = Result<Option<bool>, Error>> + Send;
    fn change(
        &self,
        change: &ChangeRef,
    ) -> impl Future<Output = Result<ChangeStatus, Error>> + Send;
    /// The latest pull request from `branch`, open, merged or closed.
    fn find_change(
        &self,
        branch: &str,
    ) -> impl Future<Output = Result<Option<ChangeStatus>, Error>> + Send;
    /// The pull requests from `branch` that were closed without a merge since
    /// then. A host that cannot tell knows of none.
    fn declined_since(
        &self,
        branch: &str,
        since: &Timestamp,
    ) -> impl Future<Output = Result<Vec<Declined>, Error>> + Send {
        let _ = (branch, since);
        async { Ok(Vec::new()) }
    }
    /// The logins that pushed to the branch of an open pull request, who opened
    /// it too. `None` when the host cannot say.
    fn pushers(
        &self,
        change: &ChangeRef,
    ) -> impl Future<Output = Result<Option<Vec<String>>, Error>> + Send {
        let _ = change;
        async { Ok(None) }
    }
    /// Whether the host has `branch`, with a pull request or without.
    fn has_branch(&self, branch: &str) -> impl Future<Output = Result<bool, Error>> + Send;
    /// Deletes `branch` on the host.
    fn delete_branch(&self, branch: &str) -> impl Future<Output = Result<(), Error>> + Send;
    /// The open pull requests that touch a path under `under`.
    fn open_changes(
        &self,
        under: &RecordPath,
    ) -> impl Future<Output = Result<Vec<ChangeStatus>, Error>> + Send;
    /// Every open pull request.
    fn all_open_changes(&self) -> impl Future<Output = Result<Vec<ChangeStatus>, Error>> + Send;
    /// The comments on a pull request, oldest first, each with who wrote
    /// it as it stands: see [`Comment::author`].
    fn comments(
        &self,
        change: &ChangeRef,
    ) -> impl Future<Output = Result<Vec<Comment>, Error>> + Send;
    /// Merges a pull request whose gate has passed.
    fn merge(&self, change: &ChangeRef) -> impl Future<Output = Result<Revision, Error>> + Send;
    /// Asks the gate to judge a pull request again. An approval alone
    /// starts no run of it, so its last verdict stands until then.
    fn run_gate(&self, change: &ChangeRef) -> impl Future<Output = Result<(), Error>> + Send;
    /// Asks the gate to judge every open pull request again, in one run
    /// where the host can.
    fn run_gate_for_all(&self) -> impl Future<Output = Result<(), Error>> + Send
    where
        Self: Sync,
    {
        async {
            for open in self.all_open_changes().await? {
                self.run_gate(&open.change).await?;
            }
            Ok(())
        }
    }
    /// How the gate's run on an open pull request stands, while its head has
    /// no verdict, or while the gate was asked for another. `None` when
    /// there is nothing to say of it: a host whose gate is no workflow never
    /// has.
    fn gate_run(
        &self,
        change: &ChangeStatus,
    ) -> impl Future<Output = Result<Option<gate_run::GateRun>, Error>> + Send {
        let _ = change;
        async { Ok(None) }
    }
    /// Closes a pull request without a merge. Its branch stays.
    fn close_change(&self, change: &ChangeRef) -> impl Future<Output = Result<(), Error>> + Send;
    /// Adds a comment of at most [`COMMENT_CHARS_MAX`] characters.
    fn comment(
        &self,
        change: &ChangeRef,
        body: &str,
    ) -> impl Future<Output = Result<(), Error>> + Send;
    /// All that the gate says of `change`, which it did not pass: which of its
    /// changes are allowed, which wait and for whom, and which are refused.
    /// On GitHub [`ChangeStatus::gate`] has the check's title alone. `None`
    /// when the gate passed it or has not judged it.
    fn gate_report(
        &self,
        change: &ChangeStatus,
    ) -> impl Future<Output = Result<Option<String>, Error>> + Send {
        let report = match &change.gate {
            Gate::Failed { summary } => Some(summary.clone()),
            Gate::Pending | Gate::Passed => None,
        };
        async { Ok(report) }
    }
    /// Who brought `revision`, a commit of the main branch: the pull
    /// request merged as it, or who pushed it; `None` when the host cannot
    /// say, or cannot say yet: the keeper asks again for a while. A host
    /// that cannot tell says `None` for every commit, so each is judged, in
    /// the end, as one nobody may vouch for.
    fn brought(
        &self,
        revision: &Revision,
    ) -> impl Future<Output = Result<Option<Brought>, Error>> + Send {
        let _ = revision;
        async { Ok(None) }
    }
}

/// Whether `path` lies under the record path `under`: a file itself, or
/// anything under a directory.
pub fn is_under(path: &str, under: &RecordPath) -> bool {
    let prefix = under.to_string();
    path == prefix || path.starts_with(&format!("{}/", prefix.trim_end_matches('/')))
}
