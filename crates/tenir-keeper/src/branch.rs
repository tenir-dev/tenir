// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One guard for a change's branch. Every change Tenir opens is a branch
//! and a pull request from it, and the host can hold the branch in five
//! ways: free, with an open pull request, a merged one, one a person closed
//! without a merge, or none at all, which a stop between the push and the
//! pull request leaves. A pull request that Tenir closed itself, because
//! the record no longer led to it, is nobody's answer: its branch is free
//! again. Each caller asks here, and opens through here.

use tenir_githost::{ChangeRef, ChangeStatus, GitHost, NewChange, State};

use crate::Error;

/// How Tenir's comment begins on a pull request of its own that it closes
/// because the record no longer leads to it. It says so before it closes
/// the pull request, so that the branch never reads as declined.
pub const CLOSED_BY_TENIR: &str = "Tenir closes this pull request without a merge";

/// What the host holds on a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Branch {
    /// Neither the branch nor a pull request from it, other than one that
    /// Tenir closed itself.
    Free,
    /// The branch, without a pull request: a push that a stop cut short,
    /// or the branch of a pull request that Tenir closed itself.
    Orphan,
    /// Its latest pull request is open.
    Open(ChangeStatus),
    /// Its latest pull request was merged.
    Merged(ChangeStatus),
    /// Its latest pull request was closed without a merge, by a person.
    /// What a person closed stays closed.
    Closed(ChangeStatus),
}

impl Branch {
    /// Whether nothing is under way or settled on the branch, so that a
    /// change may open from it.
    pub fn is_free(&self) -> bool {
        matches!(self, Self::Free | Self::Orphan)
    }
}

/// What the host holds on `name`.
pub async fn branch<H: GitHost + Sync>(host: &H, name: &str) -> Result<Branch, Error> {
    let mut found = host.find_change(name).await?;
    if let Some(closed) = found.as_ref().filter(|f| f.state == State::Closed)
        && closed_by_tenir(host, closed).await?
    {
        found = None;
    }
    Ok(match found {
        Some(found) => match found.state {
            State::Open => Branch::Open(found),
            State::Merged => Branch::Merged(found),
            State::Closed => Branch::Closed(found),
        },
        None if host.has_branch(name).await? => Branch::Orphan,
        None => Branch::Free,
    })
}

/// Whether Tenir closed `found` itself: its author, Tenir, said so on it.
async fn closed_by_tenir<H: GitHost + Sync>(host: &H, found: &ChangeStatus) -> Result<bool, Error> {
    Ok(host
        .comments(&found.change)
        .await?
        .iter()
        .any(|c| c.author == found.author && c.body.starts_with(CLOSED_BY_TENIR)))
}

/// Opens `change` from its branch. A branch without a pull request, or one
/// whose pull request was merged, is removed first, so that the change
/// starts from main; one with an open pull request, or one a person
/// closed, is not touched.
pub async fn open<H: GitHost + Sync>(host: &H, change: NewChange) -> Result<ChangeRef, Error> {
    match branch(host, &change.branch).await? {
        Branch::Free => {}
        Branch::Orphan | Branch::Merged(_) => host.delete_branch(&change.branch).await?,
        Branch::Open(found) | Branch::Closed(found) => {
            return Err(Error::Change(format!(
                "{} has pull request #{} already, {:?}",
                change.branch, found.change.number, found.state
            )));
        }
    }
    Ok(host.open_change(change).await?)
}
