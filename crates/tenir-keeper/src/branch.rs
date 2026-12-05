// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One guard for a change's branch. Every change Tenir opens is a branch
//! and a pull request from it, and the host can hold the branch in five
//! ways: free, with an open pull request, a merged one, one a person closed
//! without a merge, or none at all, which a stop between the push and the
//! pull request leaves. A pull request that Tenir closed itself, because
//! the record no longer led to it, is nobody's answer: its branch is free
//! again. A person's close counts for the history it was made in: once main
//! no longer holds the commit the pull request was made on, the branch is
//! free again too. Each caller asks here, and opens through here.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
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
    /// Tenir closed itself, or that a person closed in a history main no
    /// longer holds.
    Free,
    /// The branch, without a pull request that counts: a push that a stop
    /// cut short, or what `Free` leaves out.
    Orphan,
    /// Its latest pull request is open.
    Open(ChangeStatus),
    /// Its latest pull request was merged.
    Merged(ChangeStatus),
    /// Its latest pull request was closed without a merge, by a person, and
    /// main still holds the commit it was made on. What a person closed
    /// stays closed, until a person reopens it.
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
        && (closed_by_tenir(host, closed).await? || host.made_on_main(closed).await? == Some(false))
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

/// How a person takes back the close of Tenir's pull request `number`, as
/// the status says it.
pub fn way_back(number: u64) -> String {
    format!(
        "#{number} was closed without a merge. To let Tenir go on, reopen it. If GitHub cannot, because its branch was deleted, use \"Restore branch\" on the pull request first."
    )
}

/// The same for a change whose decline the record holds, in the file
/// `entry`: `number` is its pull request, when the host still knows it.
pub fn way_back_from_record(entry: &str, number: Option<u64>) -> String {
    let (closed, reopen) = match number {
        Some(n) => (
            format!("#{n} was closed without a merge, and the"),
            format!("reopen #{n}"),
        ),
        None => (
            "The".to_owned(),
            "reopen the change's pull request".to_owned(),
        ),
    };
    format!(
        "{closed} record holds that decline, in {entry}. To let Tenir go on, remove that file from main in a pull request, then {reopen}. If GitHub cannot reopen it, because its branch was deleted, use \"Restore branch\" on the pull request first."
    )
}

/// A change of Tenir's that a person closed without a merge, and that Tenir
/// would go on with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosedLine {
    /// The pull request, when Tenir knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    pub title: String,
    /// What a person does to let Tenir go on.
    pub way_back: String,
    /// The workload it places, for a workload's placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload: Option<tenir_record::values::WorkloadRef>,
}

/// The closed changes a tick came across, for the status.
#[derive(Debug, Default)]
pub struct Closed(Mutex<Vec<ClosedLine>>);

impl Closed {
    pub fn forget(&self) {
        if let Ok(mut lines) = self.0.lock() {
            lines.clear();
        }
    }

    pub fn lines(&self) -> Vec<ClosedLine> {
        self.0.lock().map(|l| l.clone()).unwrap_or_default()
    }

    fn add(&self, number: u64, title: &str, workload: Option<&tenir_record::values::WorkloadRef>) {
        self.say(ClosedLine {
            number: Some(number),
            title: title.to_owned(),
            way_back: way_back(number),
            workload: workload.cloned(),
        });
    }

    pub fn say(&self, line: ClosedLine) {
        if let Ok(mut lines) = self.0.lock()
            && !lines.contains(&line)
        {
            lines.push(line);
        }
    }

    /// What the host holds on `name`, kept when a person closed it.
    pub async fn branch<H: GitHost + Sync>(&self, host: &H, name: &str) -> Result<Branch, Error> {
        let found = branch(host, name).await?;
        if let Branch::Closed(closed) = &found {
            self.add(closed.change.number, &closed.title, None);
        }
        Ok(found)
    }

    /// The same for the branch of `workload`'s placement: a closed one's
    /// line names the workload, so that its state can say who it waits on.
    pub async fn placement<H: GitHost + Sync>(
        &self,
        host: &H,
        name: &str,
        workload: &tenir_record::values::WorkloadRef,
    ) -> Result<Branch, Error> {
        let found = branch(host, name).await?;
        if let Branch::Closed(closed) = &found {
            self.add(closed.change.number, &closed.title, Some(workload));
        }
        Ok(found)
    }
}
