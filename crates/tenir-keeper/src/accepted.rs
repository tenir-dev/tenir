// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The gate, kept on main. Whoever can write to the record can push to main,
//! or merge a pull request whose check failed, and a check run can be
//! forged by anyone who holds the gate's key. So the keeper judges each
//! commit on main itself, with the gate's own judgement, before the GitOps
//! engine may apply it: it pins the engine's applications to the last
//! commit that passed, judged from the commit the cluster runs, as the
//! pull request that brought it. A commit that did not pass is refused
//! with one decision for ops, and Tenir changes nothing until main passes
//! again: a later commit that passes, judged from what the cluster runs,
//! moves the cluster on, as a revert of main does.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tenir_cluster::gitops::GitOpsEngine;
use tenir_githost::{Brought, Files, Gate, GitHost, NewChange, Revision};
use tenir_packs::Index;
use tenir_packs::gate::{self, Asked};
use tenir_record::decision::{Crew, Decision, DecisionKind, DecisionOption};
use tenir_record::values::Timestamp;
use tenir_record::{Name, RecordError, Snapshot, Version};

use crate::branch;
use crate::execute::Checker;
use crate::{Error, Keeper, RecordSource, Status, now};

/// What the gate checks besides the record, from the two revisions, as
/// errors of the head: the wraps in the registry, as `tenir verify` reads
/// them.
pub type More = dyn Fn(&Snapshot, &Snapshot) -> Vec<RecordError> + Send + Sync;

/// The gate as the keeper judges main's commits with it.
#[derive(Clone)]
pub struct Judge {
    more: Arc<More>,
}

impl Judge {
    /// The gate, with `more` checked besides the record.
    pub fn new(more: Arc<More>) -> Self {
        Self { more }
    }

    /// The gate without the registry.
    pub fn offline() -> Self {
        Self::new(Arc::new(|_, _| Vec::new()))
    }

    /// The gate's verdict on the change from `base` to `head` of the record
    /// in `repo`, brought by `brought`: passed, or why not. Nobody vouches
    /// for a commit the host cannot say who brought: being its author meets
    /// no crew's need, and nobody approved it.
    pub fn judge(
        &self,
        repo: &Path,
        base: &str,
        head: &str,
        brought: Option<&Brought>,
        packs: &Index,
    ) -> Result<(), String> {
        let asked = Asked {
            actor: brought.map_or("", |b| b.actor.as_str()),
            pushers: brought.and_then(|b| b.pushers.as_deref()),
            approvals: brought.map_or(&[][..], |b| b.approvals.as_slice()),
            now: brought.and_then(|b| b.at).unwrap_or_else(now),
        };
        let report = gate::judge(repo, base, head, asked, packs, self.more.as_ref())?;
        if report.passed {
            Ok(())
        } else {
            Err(report.to_text())
        }
    }
}

/// The cause of the decision about a commit that did not pass.
pub fn cause(commit: &str) -> String {
    format!("refused/{commit}")
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

/// The gate's report in one line: its first lines that say something.
fn summary(why: &str) -> String {
    let mut line = why
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join("; ");
    if line.len() > 400 {
        let mut end = 400;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push('…');
    }
    line
}

/// The decision for ops about `commit`, which did not pass the gate, while
/// the cluster stays on `applied`.
pub fn decision(cluster: &Name, commit: &str, applied: &str, why: &str, at: Timestamp) -> Decision {
    let option = |id: &str, summary: String, cost: &str| DecisionOption {
        id: Name::new(id).unwrap_or_else(|e| unreachable!("{e}")),
        summary,
        cost: cost.into(),
    };
    let applied = short(applied);
    Decision {
        kind: DecisionKind::Decision,
        version: Version::V1alpha1,
        cluster: cluster.clone(),
        owner: Crew::Ops,
        cause: cause(commit),
        about: None,
        question: format!(
            "Commit {} on main did not pass the gate, so Tenir does not apply it and the cluster stays on {applied}: {}",
            short(commit),
            summary(why)
        ),
        options: vec![
            option(
                "revert",
                format!("Put main back to {applied}, which the cluster runs."),
                "Every commit on main since then is undone; each can come back in a pull request that passes the gate.",
            ),
            option(
                "keep",
                "Leave main as it is, and fix it with a pull request that passes the gate.".into(),
                "Until main passes again, Tenir applies nothing newer and changes nothing on the platform.",
            ),
        ],
        fallback: format!(
            "The cluster stays on {applied}, and Tenir changes nothing until main passes the gate again."
        ),
        opened_at: at,
        answer: None,
        withdrawn: None,
    }
}

/// Whether `revision` names a commit in full, as a pin does, rather than a
/// branch.
fn is_commit(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git(repo: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// The commits of main from `from`, which it holds, to `to`, oldest first
/// along the first parents: each merge is one commit, as its pull request
/// brought it. When main no longer holds `from`, as after a force push,
/// `to` alone.
pub fn commits_since(repo: &Path, from: &str, to: &str) -> Vec<String> {
    if git(repo, &["merge-base", "--is-ancestor", from, to]).is_some()
        && let Some(out) = git(
            repo,
            &[
                "rev-list",
                "--first-parent",
                "--reverse",
                &format!("{from}..{to}"),
            ],
        )
    {
        return String::from_utf8_lossy(&out)
            .lines()
            .map(str::to_owned)
            .collect();
    }
    vec![to.to_owned()]
}

/// The files that make `to`'s tree into `from`'s: each that differs, as
/// `from` has it, or deleted.
fn files_back(repo: &Path, from: &str, to: &str) -> Result<Files, Error> {
    let names = git(
        repo,
        &["diff", "--name-only", "-z", "--no-renames", from, to],
    )
    .ok_or_else(|| Error::Change(format!("comparing {from} with {to}")))?;
    let mut files = Files::new();
    for name in String::from_utf8_lossy(&names)
        .split('\0')
        .filter(|n| !n.is_empty())
    {
        let bytes = git(repo, &["cat-file", "blob", &format!("{from}:{name}")]);
        files.insert(name.to_owned(), bytes);
    }
    Ok(files)
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Judges main's commits since the one the cluster runs, pins the GitOps
    /// engine's applications to the last that passed, and refuses the first
    /// that did not: `Some` with what the tick did then, and `None` when
    /// main passes and the tick goes on.
    pub(crate) async fn keep_main(
        &self,
        judge: &Judge,
        head: &Revision,
    ) -> Result<Option<Status>, Error> {
        let engine = |e: tenir_cluster::Error| Error::Engine(e.to_string());
        let target = self.gitops.target(&self.app).await.map_err(engine)?;
        if !target.keeps_a_pin {
            if !self.said_unpinned.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "tenir keeper: Argo CD's applications do not keep a pin yet, so {}/{} applies main as it is; \
                     the keeper judges main's commits once the record's applications carry the pin",
                    self.app.namespace, self.app.name
                );
            }
            return Ok(None);
        }
        // Until the first pin, the cluster runs what Argo CD synced last.
        let from = if is_commit(&target.revision) {
            Some(target.revision.clone())
        } else {
            target.synced.clone()
        };
        let Some(mut accepted) = from else {
            return Ok(None);
        };
        let mut refused: Option<(String, String)> = None;
        if accepted != head.0 {
            let repo = self.source.repository().await?;
            for commit in commits_since(&repo, &accepted, &head.0) {
                let key = (accepted.clone(), commit.clone());
                let cached = self.refused.lock().ok().and_then(|r| r.get(&key).cloned());
                let why = match cached {
                    Some(why) => Some(why),
                    None => {
                        let brought = self.host.brought(&Revision(commit.clone())).await?;
                        // The gate blocks on Git and, for the wraps, on the
                        // registry, in a thread of its own.
                        let judged = std::thread::scope(|scope| {
                            scope
                                .spawn(|| {
                                    judge.judge(
                                        &repo,
                                        &accepted,
                                        &commit,
                                        brought.as_ref(),
                                        &self.packs,
                                    )
                                })
                                .join()
                        })
                        .unwrap_or_else(|_| Err("the gate stopped before its verdict".into()));
                        judged.err()
                    }
                };
                match why {
                    None => {
                        accepted = commit;
                        refused = None;
                    }
                    Some(why) => {
                        if let Ok(mut cache) = self.refused.lock() {
                            cache.insert(key, why.clone());
                        }
                        refused.get_or_insert((commit, why));
                    }
                }
            }
        }
        for app in [&self.app, &self.apps] {
            let at = if app == &self.app {
                target.revision.clone()
            } else {
                self.gitops.target(app).await.map_err(engine)?.revision
            };
            if at != accepted {
                self.gitops.pin(app, &accepted).await.map_err(engine)?;
                eprintln!(
                    "tenir keeper: {}/{} applies {accepted}, the last commit on main that passed the gate",
                    app.namespace, app.name
                );
            }
        }
        match refused {
            None => Ok(None),
            Some((commit, why)) => self.refuse(head, &accepted, &commit, &why).await.map(Some),
        }
    }

    /// While main holds `commit`, which did not pass the gate: Tenir's own
    /// changes about it merge once their gate passed, ops' answer acts, and
    /// otherwise the decision about it opens.
    async fn refuse(
        &self,
        head: &Revision,
        applied: &str,
        commit: &str,
        why: &str,
    ) -> Result<Status, Error> {
        eprintln!(
            "tenir keeper: commit {commit} on main did not pass the gate, so the cluster stays on {applied}: {}",
            summary(why)
        );
        let status = Status::Refused {
            revision: commit.to_owned(),
            applied: applied.to_owned(),
            why: summary(why),
        };
        let (record, _) = self.source.record(head).await?;
        let decide = format!("{}repair/decide-refused-", self.branch_prefix);
        let revert = format!("{}repair/refused-", self.branch_prefix);
        for open in self.open_now().await? {
            let branch = &open.change.branch;
            if (branch.starts_with(&decide) || branch.starts_with(&revert))
                && self.own(&record, &open)
                && open.gate == Gate::Passed
            {
                let revision = self.host.merge(&open.change).await?;
                return Ok(Status::Merged {
                    change: open.change.number,
                    revision: revision.0,
                });
            }
        }
        let cause = cause(commit);
        let found = record
            .decisions
            .iter()
            .find(|(_, d)| d.cluster == self.cluster && d.cause == cause);
        if let Some((id, decided)) = found {
            let reverts = decided
                .answer
                .as_ref()
                .is_some_and(|a| a.option.as_str() == "revert");
            let branch = format!("{revert}{}-revert", short(commit));
            if reverts && branch::branch(&self.host, &branch).await?.is_free() {
                let repo = self.source.repository().await?;
                let files = files_back(&repo, applied, &head.0)?;
                let title = format!(
                    "Put main back to {}, which the cluster runs",
                    short(applied)
                );
                let change = branch::open(
                    &self.host,
                    NewChange {
                        branch,
                        title: title.clone(),
                        body: format!(
                            "Ops answered {id}: revert. Every file is as it was at {applied}, the last commit on main that passed the gate. What main took since is undone; each change can come back in a pull request that passes the gate."
                        ),
                        files,
                    },
                )
                .await?;
                return Ok(Status::Opened {
                    change: change.number,
                    title,
                });
            }
            return Ok(status);
        }
        let decision = decision(&self.cluster, commit, applied, why, now());
        Ok(self
            .open_decision(&record, &format!("refused-{}", short(commit)), &decision)
            .await?
            .unwrap_or(status))
    }

    /// Withdraws an open decision about a refused commit once main passes
    /// the gate again.
    pub(crate) async fn withdraw_refused(
        &self,
        record: &Snapshot,
        head: &Revision,
    ) -> Result<Option<Status>, Error> {
        for (id, decided) in &record.decisions {
            if decided.cluster != self.cluster
                || !decided.cause.starts_with("refused/")
                || !decided.is_open()
            {
                continue;
            }
            let why = format!("main passes the gate again, at {}.", short(&head.0));
            if let Some(status) = self.withdraw(record, id, decided, why).await? {
                return Ok(Some(status));
            }
        }
        Ok(None)
    }
}
