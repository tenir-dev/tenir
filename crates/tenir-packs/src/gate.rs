// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The gate, once: what `tenir verify` judges, what the local Git host's
//! gate judges for the suite and the tests, read from Git as data. Each
//! caller gives the pack index, and what it can check besides, such as
//! the registry's view of the wraps.

use std::path::Path;
use std::process::Command;

use tenir_charter::{Outcome, Report, Request, Revision, placements, starts, verdict};
use tenir_record::values::Timestamp;
use tenir_record::{RecordError, Snapshot};

use crate::Index;
use crate::render::{ArgoCd, check_change_reverting};

/// Who asks the gate, and when.
#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    /// The login of the change's author.
    pub actor: &'a str,
    /// The logins that pushed to it, or `None` when the Git host cannot
    /// say, as for a pull request from a fork.
    pub pushers: Option<&'a [String]>,
    /// The logins that approved its head.
    pub approvals: &'a [String],
    /// The moment it is judged at.
    pub now: Timestamp,
}

/// What the gate says of a report: the change passes, waits for approvals,
/// or fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    Passed,
    Waiting,
    Failed(String),
}

/// The gate's report on the change from `base` to `head` in the record
/// repository `repo`. `more` adds what the caller checks besides, from the
/// two revisions, as errors of the head.
pub fn judge(
    repo: &Path,
    base: &str,
    head: &str,
    asked: Asked<'_>,
    packs: &Index,
    more: &dyn Fn(&Snapshot, &Snapshot) -> Vec<RecordError>,
) -> Result<Report, String> {
    let read = |which: &str, revision: &str| {
        Snapshot::from_git(repo, revision)
            .map_err(|e| format!("reading the {which}revision {revision}: {e}"))
    };
    let (base_snapshot, base_errors) = read("base ", base)?;
    let (head, mut head_errors) = read("head ", head)?;
    let base_commit = commit_of(repo, base)?;
    let base = base_snapshot;
    let earlier = |revision: &str| read("", revision).ok().map(|(s, _)| s);
    let mismatches = check_change_reverting(&base, &head, packs, &ArgoCd, &earlier);
    let rendered = mismatches.is_empty();
    head_errors.extend(mismatches.into_iter().map(|m| RecordError {
        path: m.path,
        field: String::new(),
        message: m.message,
    }));
    head_errors.extend(placements(&base, &head));
    head_errors.extend(crate::render::agent::back_faults(&base, &head));
    head_errors.extend(starts(&base, &head, &base_commit));
    head_errors.extend(more(&base, &head));
    Ok(verdict(
        Revision {
            snapshot: &base,
            errors: &base_errors,
        },
        Revision {
            snapshot: &head,
            errors: &head_errors,
        },
        Request {
            actor: asked.actor,
            pushers: asked.pushers,
            approvals: asked.approvals,
            rendered,
            now: asked.now,
        },
        packs,
    ))
}

/// What the gate says of a report: it waits while changes need approvals
/// and none is refused, and fails on any error or refusal.
pub fn said(report: &Report) -> Said {
    if report.passed {
        Said::Passed
    } else if report.errors.is_empty()
        && report
            .verdicts
            .iter()
            .all(|v| !matches!(v.outcome, Outcome::Refused { .. }))
    {
        Said::Waiting
    } else {
        Said::Failed(report.to_text())
    }
}

/// The full commit id of a revision.
fn commit_of(repo: &Path, revision: &str) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", &format!("{revision}^{{commit}}")])
        .output()
        .map_err(|e| format!("running git rev-parse: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{revision} is not a commit of the record repository"
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
