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

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tenir_cluster::gitops::{GitOpsEngine, is_commit};
use tenir_githost::{Brought, Files, Gate, GitHost, NewChange, Revision};
use tenir_packs::Index;
use tenir_packs::gate::{self, Asked};
use tenir_packs::model::PackTree;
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

/// How long the keeper asks the Git host again, by default, who brought a
/// commit onto main, from when it first asked: a commit's own times are its
/// author's to write. GitHub ties a merge to its pull request within
/// seconds, as a rule.
pub const ASK_AGAIN_FOR: Duration = Duration::from_secs(5 * 60);

/// How long what the keeper knows of a commit stands without being judged
/// anew.
pub const JUDGE_AGAIN_AFTER: Duration = Duration::from_secs(5 * 60);

/// What the keeper makes of a commit on main.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    Passed,
    /// The Git host does not say yet who brought it.
    Unnamed,
    /// Refused, and why.
    Refused(String),
}

/// A commit that did not pass, as the keeper last judged it.
#[derive(Debug, Clone)]
struct Held {
    verdict: Verdict,
    /// Who the Git host said brought it.
    brought: Option<Brought>,
    at: Instant,
}

/// What the keeper knows of main's commits that are not accepted: a cache,
/// made again by asking and judging anew.
#[derive(Debug, Default)]
pub(crate) struct Memory {
    /// By the commit they were judged from and the commit.
    held: BTreeMap<(String, String), Held>,
    /// When the keeper first asked who brought a commit and the Git host
    /// did not say all of it.
    asked_since: BTreeMap<String, Instant>,
    /// What the log says already.
    said: BTreeSet<String>,
    /// The last commit whose record was read and holds no model.
    without_models: Option<String>,
    /// The last commit whose record was read and holds nothing that
    /// `tenir-serving` applies.
    without_serving: Option<String>,
    /// The applications for models that the keeper may not pin, by name.
    unpinned: BTreeSet<String>,
}

impl Memory {
    /// Forgets all but `commits`, those judged now, and what was judged
    /// from anything but `accepted`.
    fn keep(&mut self, accepted: &str, commits: &[String]) {
        self.held
            .retain(|(from, commit), _| from == accepted && commits.contains(commit));
        self.asked_since
            .retain(|commit, _| commits.contains(commit));
    }
}

/// The cause of the decision about a commit that did not pass.
pub fn cause(commit: &str) -> String {
    format!("refused/{commit}")
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

/// How long a summary may be: an error about an image names three images
/// by their digests before it says what is wrong.
const SUMMARY: usize = 1000;

/// The gate's report in one line: its first lines that say something.
fn summary(why: &str) -> String {
    let mut line = why
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join("; ");
    if line.len() > SUMMARY {
        let mut end = SUMMARY;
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

impl<H, S, G, C> Keeper<H, S, G, C> {
    /// The applications for models that the keeper may not pin, by name.
    pub(crate) fn unpinned(&self) -> Vec<String> {
        self.refused
            .lock()
            .map(|memory| memory.unpinned.iter().cloned().collect())
            .unwrap_or_default()
    }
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
    ///
    /// The verdict on a commit rests on who the Git host says brought it. A
    /// host may say that only some time after the merge, so until
    /// `ask_again_for` has passed the keeper neither refuses nor applies a
    /// commit that nobody is named for: it asks again on each tick.
    pub(crate) async fn keep_main(
        &self,
        judge: &Judge,
        head: &Revision,
    ) -> Result<Option<Status>, Error> {
        let engine = |e: tenir_cluster::Error| Error::Engine(e.to_string());
        let target = match self.gitops.target(&self.app).await {
            Ok(target) => target,
            // No application yet: nothing applies the record, and the first
            // build that brings the application may open. Once a platform is
            // on the record, an application that is gone is an error.
            Err(tenir_cluster::Error::Missing(what)) => {
                let (record, _) = self.source.record(head).await?;
                if record
                    .platforms
                    .get(&self.cluster)
                    .is_some_and(|p| !p.components.is_empty())
                {
                    return Err(engine(tenir_cluster::Error::Missing(what)));
                }
                self.say_once(format!(
                    "{what} is not on the cluster, so nothing applies the record yet; \
                     the keeper judges main's commits once it is"
                ));
                return Ok(None);
            }
            Err(e) => return Err(engine(e)),
        };
        if !target.keeps_a_pin {
            self.say_once(format!(
                "Argo CD's applications do not keep a pin yet, so {}/{} applies main as it is; \
                 the keeper judges main's commits once the record's applications carry the pin",
                self.app.namespace, self.app.name
            ));
            return Ok(None);
        }
        // Until the first pin, the cluster runs what Argo CD synced last.
        // Before it has synced anything, as on a cluster whose platform is
        // not built yet, the keeper judges from main as it finds it.
        let from = [Some(&target.revision), target.synced.as_ref()]
            .into_iter()
            .flatten()
            .find(|r| is_commit(r));
        let mut accepted = match from {
            Some(from) => from.clone(),
            None => {
                // From a record that does not read, no commit could pass:
                // the tick says what is wrong with it.
                let (_, errors) = self.source.record(head).await?;
                if !errors.is_empty() {
                    return Ok(None);
                }
                self.say_once(format!(
                    "Argo CD has applied no commit of the record yet, so the keeper judges main's commits from {}",
                    head.0
                ));
                head.0.clone()
            }
        };
        // The first commit since `accepted` that is not accepted, and why:
        // refused, or `None` while nobody is named for it.
        let mut stopped: Option<(String, Option<String>)> = None;
        let mut commits = Vec::new();
        if accepted != head.0 {
            let repo = self.source.repository().await?;
            commits = commits_since(&repo, &accepted, &head.0);
            for commit in &commits {
                // The first that stops main, and main's head, are asked
                // about on every tick; what is between them now and then.
                let asked_each_tick = stopped.is_none() || commit == &head.0;
                match self
                    .verdict(judge, &repo, &accepted, commit, asked_each_tick)
                    .await?
                {
                    Verdict::Passed => {
                        accepted = commit.clone();
                        stopped = None;
                    }
                    Verdict::Unnamed => {
                        stopped.get_or_insert((commit.clone(), None));
                    }
                    Verdict::Refused(why) => {
                        stopped.get_or_insert((commit.clone(), Some(why)));
                    }
                }
            }
        }
        if let Ok(mut memory) = self.refused.lock() {
            memory.keep(&accepted, &commits);
        }
        let mut unpinned = BTreeSet::new();
        for app in [&self.app, &self.apps, &self.serving_app, &self.models] {
            let at = if app == &self.app {
                target.revision.clone()
            } else {
                match self.gitops.target(app).await {
                    Ok(target) => target.revision,
                    // It comes with the first component under `serving/`, in
                    // a commit that `tenir-system` applies. Once that sync has
                    // ended, it is gone by another hand, and the log says so. A step
                    // that waits for it says so too, and nothing else needs it.
                    Err(tenir_cluster::Error::Missing(what)) if app == &self.serving_app => {
                        if self.applies_serving(&accepted).await?
                            && self
                                .gitops
                                .objects_applied(&self.app, &accepted, &[])
                                .await
                                .map_err(engine)?
                                .succeeded
                        {
                            self.say_once(format!(
                                "{what} is not on the cluster, though the record at {accepted} has it, so nothing \
                                 applies what models run on; the keeper goes on with the rest of the platform"
                            ));
                        }
                        continue;
                    }
                    // Without the models' application, nothing of a model
                    // reaches the cluster, and tasks and agents go on. The
                    // plan tells ops what to do about it.
                    Err(tenir_cluster::Error::Missing(what)) if app == &self.models => {
                        if !self.models_may_be_missing(&accepted).await? {
                            self.say_once(format!(
                                "{what} is not on the cluster, so nothing applies the models that are placed; \
                                 the keeper goes on with the rest of the platform"
                            ));
                        }
                        continue;
                    }
                    Err(e) => return Err(engine(e)),
                }
            };
            if at != accepted {
                // The two for models hold models alone: where the keeper may
                // not pin one, the plan tells ops what to apply.
                let for_models = app == &self.serving_app || app == &self.models;
                match self.gitops.pin(app, &accepted).await {
                    Err(e) if for_models => {
                        if e.refused() {
                            unpinned.insert(app.name.clone());
                        }
                        self.say_once(format!(
                            "{}/{} could not be pinned to {accepted}, so nothing new for models reaches the cluster: \
                             {e}. The Role tenir-keeper-pin lets the keeper pin it; the keeper goes on with the rest \
                             of the platform and tries again at each tick",
                            app.namespace, app.name
                        ));
                        continue;
                    }
                    pinned => pinned.map_err(engine)?,
                }
                eprintln!(
                    "tenir keeper: {}/{} applies {accepted}, the last commit on main that passed the gate",
                    app.namespace, app.name
                );
            }
        }
        if let Ok(mut memory) = self.refused.lock() {
            memory.unpinned = unpinned;
        }
        match stopped {
            None => Ok(None),
            Some((commit, None)) => {
                self.say_once(format!(
                    "the Git host does not say yet who brought commit {commit} onto main, so the keeper asks again \
                     on each tick, for {}s at most, and the cluster stays on {accepted} meanwhile",
                    self.ask_again_for.as_secs()
                ));
                Ok(Some(Status::Unnamed {
                    revision: commit,
                    applied: accepted,
                }))
            }
            Some((commit, Some(why))) => {
                self.refuse(head, &accepted, &commit, &why).await.map(Some)
            }
        }
    }

    /// Whether the application for `models/` may be missing while the record
    /// at `commit` is applied: where that record holds nothing that serves a
    /// model, as on a platform without models, and where it brings the
    /// application itself, so that Argo CD makes it once it applies the
    /// commit. Else someone else has to apply it, and the log says that it is
    /// gone. A commit without models is read once, not on every tick.
    async fn models_may_be_missing(&self, commit: &str) -> Result<bool, Error> {
        let known = self
            .refused
            .lock()
            .is_ok_and(|m| m.without_models.as_deref() == Some(commit));
        if known {
            return Ok(true);
        }
        let (record, _) = self.source.record(&Revision(commit.to_owned())).await?;
        let models = format!("platform/{}/models/", self.cluster);
        let has = record.files.keys().any(|path| path.starts_with(&models));
        if !has && let Ok(mut memory) = self.refused.lock() {
            memory.without_models = Some(commit.to_owned());
        }
        Ok(!has || crate::plan::brings_application(&record, &self.cluster, &self.models.name))
    }

    /// Whether the record at `commit` holds a component that `tenir-serving`
    /// applies. A commit without one is read once, not on every tick.
    async fn applies_serving(&self, commit: &str) -> Result<bool, Error> {
        let known = self
            .refused
            .lock()
            .is_ok_and(|m| m.without_serving.as_deref() == Some(commit));
        if known {
            return Ok(false);
        }
        let (record, _) = self.source.record(&Revision(commit.to_owned())).await?;
        let has = record.platforms.get(&self.cluster).is_some_and(|platform| {
            platform.components.iter().any(|c| {
                self.packs
                    .get(c.pack.as_str())
                    .is_some_and(|pack| pack.tree == PackTree::Serving)
            })
        });
        if !has && let Ok(mut memory) = self.refused.lock() {
            memory.without_serving = Some(commit.to_owned());
        }
        Ok(has)
    }

    /// What the keeper has said in the log once, and does not say again.
    pub fn said(&self) -> Vec<String> {
        self.refused
            .lock()
            .map(|memory| memory.said.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Says `line` in the log, unless the keeper said it already.
    pub(crate) fn say_once(&self, line: String) {
        if let Ok(mut memory) = self.refused.lock()
            && memory.said.insert(line.clone())
        {
            eprintln!("tenir keeper: {line}");
        }
    }

    /// The verdict on `commit`, judged from `accepted`. A refusal stands
    /// only while the Git host says the same of who brought the commit, and
    /// is judged anew after `judge_again_after` even then, since the registry may
    /// answer otherwise. A refusal that rests on what the host has not said
    /// yet is no verdict until the keeper has asked for `ask_again_for`.
    async fn verdict(
        &self,
        judge: &Judge,
        repo: &Path,
        accepted: &str,
        commit: &str,
        asked_each_tick: bool,
    ) -> Result<Verdict, Error> {
        let key = (accepted.to_owned(), commit.to_owned());
        let held = self
            .refused
            .lock()
            .ok()
            .and_then(|m| m.held.get(&key).cloned())
            .filter(|h| h.at.elapsed() < self.judge_again_after);
        if let Some(held) = &held
            && !asked_each_tick
        {
            return Ok(held.verdict.clone());
        }
        let brought = self.host.brought(&Revision(commit.to_owned())).await?;
        if let Some(held) = held
            && held.brought == brought
            && brought.as_ref().is_some_and(Brought::is_complete)
        {
            return Ok(held.verdict);
        }
        let (named, complete) = brought
            .as_ref()
            .map_or((false, false), |b| (b.names_someone(), b.is_complete()));
        let waits = !complete && {
            let mut memory = match self.refused.lock() {
                Ok(memory) => memory,
                Err(poisoned) => poisoned.into_inner(),
            };
            let since = memory
                .asked_since
                .entry(commit.to_owned())
                .or_insert_with(Instant::now);
            since.elapsed() < self.ask_again_for
        };
        // Nobody is named: a verdict now could be another once somebody is.
        let verdict = if waits && !named {
            Verdict::Unnamed
        } else {
            // The gate blocks on Git and, for the wraps, on the registry, in
            // a thread of its own.
            let judged = std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        judge.judge(
                            repo,
                            accepted,
                            commit,
                            brought.as_ref().filter(|b| b.names_someone()),
                            &self.packs,
                        )
                    })
                    .join()
            })
            .unwrap_or_else(|_| Err("the gate stopped before its verdict".into()));
            match judged {
                Ok(()) => return Ok(Verdict::Passed),
                Err(_) if waits => Verdict::Unnamed,
                Err(why) if named => Verdict::Refused(why),
                Err(why) => Verdict::Refused(format!(
                    "the Git host named nobody who brought it, asked for {}s; {why}",
                    self.ask_again_for.as_secs()
                )),
            }
        };
        if let Ok(mut memory) = self.refused.lock() {
            let held = Held {
                verdict: verdict.clone(),
                brought,
                at: Instant::now(),
            };
            memory.held.insert(key, held);
        }
        Ok(verdict)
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
        self.say_once(format!(
            "commit {commit} on main did not pass the gate, so the cluster stays on {applied}: {}",
            summary(why)
        ));
        let status = Status::Refused {
            revision: commit.to_owned(),
            applied: applied.to_owned(),
            why: summary(why),
        };
        let (record, errors) = self.source.record(head).await?;
        self.withdraw_leftovers(&record, errors.is_empty(), head)
            .await?;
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
            if reverts && self.closed.branch(&self.host, &branch).await?.is_free() {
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
