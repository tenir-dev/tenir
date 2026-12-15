// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! An accepted agent is tried before it serves its callers.
//!
//! Every first placement of an agent carries the mark `trying` in its entry
//! ([`tenir_record::platform::PlacedAgent::trying`]): the entry is the
//! accepted file, at its accepted size, with its accepted reach and model,
//! but its file lists the team's trial account alone as its caller, so the
//! session driver refuses every other caller on every route. The change
//! that places it is the change that places an agent, of the same class and
//! with the same approval.
//!
//! Once the door serves the entry and the team's driver has had time to read
//! its file, the keeper tries it with the trial's own Job and table
//! ([`crate::agent_trial`]), through the candidate route, under the team's
//! trial account and the guard on the keeper's right. Its Job is labelled
//! with the number of the change that placed the entry, as a declaration's
//! trial is with its pull request's. What the trial comes to:
//!
//! - **The agent's own 200**, with or without a measured start: Tenir lets
//!   the callers in by a change of its own, which takes the mark off the
//!   entry and nothing else, and which it merges alone: the gate checks that
//!   only the mark went and that the entry is the accepted file. From then
//!   on the agent is placed as any other.
//! - **One of the trial's two refusals**: the agent stays placed and serves
//!   nobody. Its status says why, in the refusal's own words, and so does
//!   one comment on the pull request that accepted it (its declaration's,
//!   or else the change that placed it), and ops are told once. No decision
//!   is opened: no answer of ops' mends an image. The way on is an accepted
//!   change of its image, which Tenir places over the entry and tries again,
//!   or the workload's file taken away, and Tenir takes the agent off at
//!   once. The comment is the record of the refusal: a keeper that restarts
//!   reads it back and does not try that entry again.
//! - **A trial that tells nothing**, or one that could not run: no pass. The
//!   keeper tries again after a pause that doubles from
//!   [`FIRST_PAUSE`] up to [`PAUSE_CAP`], says in the status what the last
//!   trial saw and when the next runs, and tells ops once after
//!   [`TOLD_AFTER`] of it.
//!
//! An entry placed before this release carries no mark, and serves as it
//! did: nothing of this touches it.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use tenir_githost::{ChangeRef, GitHost, NewChange, Revision, State};
use tenir_record::Snapshot;
use tenir_record::platform::{PlacedAgent, Platform};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::workload::Workload;

use crate::agent_trial::{self, Size, Verdict};
use crate::branch::Branch;
use crate::declare::Declaration;
use crate::execute::Checker;
use crate::trial::{AgentRun, Trials};
use crate::{Error, Keeper, RecordSource, Status, execute, materialise};

/// The first pause before an agent tried before it serves is tried again,
/// after a trial that told nothing. Each pause after it is twice as long,
/// up to [`PAUSE_CAP`].
pub const FIRST_PAUSE: Duration = Duration::from_secs(60);

/// The longest pause between two trials of an agent tried before it serves:
/// 1, 2, 4, 8 and 16 minutes, then every 30.
pub const PAUSE_CAP: Duration = Duration::from_secs(30 * 60);

/// How long trials that tell nothing go on before ops are told, once.
pub const TOLD_AFTER: Duration = Duration::from_secs(60 * 60);

/// What a placement change says of an agent placed to be tried before it
/// serves.
pub const PLACED_WORDS: &str = "It is tried before it serves: its file lists only the team's trial account as its caller, so the team's session driver refuses every other caller on every route, until the keeper's trial of it through the door's candidate route passes, and Tenir lets its callers in by a change of its own.";

/// The first words of the status of an agent tried before it serves.
pub const NOT_SERVING: &str = "it is placed, and serves no caller yet";

/// The first words of the status of an agent whose trial refused its image.
pub const REFUSED: &str =
    "it is placed, and serves no caller: its trial before it serves refused the image";

/// What an owner does with an agent whose trial refused its image, said on
/// the pull request that accepted it.
pub const WHAT_NEXT: &str = "Its entry stays on the platform and serves nobody: the team's session driver refuses every caller but the trial's. Change the image so that it listens on `$PORT`, which Agent Substrate sets to 80, and answers 200 on its ready path once it can take requests, within the wakeup probe's 30 seconds of starting, and have the change accepted: Tenir places it over the entry and tries it again before it serves. Or take the workload's file away, and Tenir takes the agent off at once. No decision is opened: no answer of ops' mends an image.";

/// The title of the change that lets an agent's callers in.
pub fn let_in_title(workload: &WorkloadRef, cluster: &tenir_record::Name) -> String {
    format!("Let the callers of {workload} in on {cluster}")
}

/// The title of the change that takes off an agent that never served.
pub fn take_off_title(workload: &WorkloadRef, cluster: &tenir_record::Name) -> String {
    format!("Take {workload} off {cluster}")
}

/// What the change that lets an agent's callers in says.
pub fn let_in_body(workload: &WorkloadRef) -> String {
    format!(
        "The trial of `{workload}`, placed to be tried before it serves, passed: through the door's candidate route, at its accepted size, its ready path answered 200. Tenir takes the mark `trying` off its entry, and nothing else, so its file lists its callers again and the team's session driver admits them. The gate checks that only the mark goes and that the entry is the accepted file, which was placed with the charter's approval: this change is Tenir's own, whatever the charter asks for a placement."
    )
}

/// What the status says of an agent whose trial passed, while the change
/// that lets its callers in is open.
pub fn passed_words(number: u64) -> String {
    format!(
        "{NOT_SERVING}: its trial passed, and Tenir lets its callers in in #{number}, a change of its own that it merges alone"
    )
}

/// The status of an agent whose trial refused its image, with the
/// refusal's own words.
pub fn refused_words(why: &str) -> String {
    format!("{REFUSED}: {why}")
}

/// The pause before trial `tries + 1`, after `tries` trials that told
/// nothing: [`FIRST_PAUSE`] doubled for each, at most [`PAUSE_CAP`], with
/// `first` and `cap` in the place of those.
pub fn pause(tries: u32, first: Duration, cap: Duration) -> Duration {
    let doubled = first.saturating_mul(1u32 << tries.saturating_sub(1).min(16));
    doubled.min(cap)
}

/// The mark of the comment that records a refusal of an entry, by its
/// hash.
fn refused_mark(hash: &str) -> String {
    format!("<!-- tenir:serving-trial refused {hash} -->")
}

/// The branch of the change that lets an entry's callers in.
fn let_in_branch(prefix: &str, entry: &PlacedAgent, hash: &str) -> String {
    format!(
        "{prefix}serve/{}/{}-{hash}",
        entry.workload.team, entry.workload.name
    )
}

/// The branch of the change that takes off an agent that never served.
fn take_off_branch(prefix: &str, entry: &PlacedAgent, hash: &str) -> String {
    format!(
        "{prefix}take-off/{}/{}-{hash}",
        entry.workload.team, entry.workload.name
    )
}

/// The number of the change that placed `entry`, whose file is `file`:
/// the change that placed it again over an entry tried before it serves,
/// or its first placement. The trial's Job is labelled with it.
async fn placement_number<H: GitHost + Sync>(
    host: &H,
    prefix: &str,
    entry: &PlacedAgent,
    file: &Workload,
) -> Option<u64> {
    for branch in [
        materialise::again_branch(prefix, entry),
        materialise::branch(prefix, &entry.workload, file),
    ] {
        if let Ok(Some(found)) = host.find_change(&branch).await
            && found.state == State::Merged
        {
            return Some(found.change.number);
        }
    }
    None
}

/// What a declaration is to the trial's Jobs: the team, and the number they
/// are labelled with.
fn as_declaration(entry: &PlacedAgent, number: u64) -> Declaration {
    Declaration {
        change: ChangeRef {
            number,
            branch: String::new(),
        },
        workload: entry.workload.clone(),
        author: String::new(),
        head: Revision(String::new()),
        image: entry.image.to_string(),
        declared: entry.form(),
    }
}

/// Ends the trial's Job of `placed`, an agent tried before it serves, before
/// anything is placed over it: its sessions are the trial's alone.
pub(crate) async fn end_trial<H: GitHost + Sync>(
    host: &H,
    trials: &dyn Trials,
    prefix: &str,
    placed: &PlacedAgent,
    file: &Workload,
) {
    let form = placed.form();
    let file = if placed.image == file.image {
        file
    } else {
        &form
    };
    if let Some(number) = placement_number(host, prefix, placed, file).await {
        trials.end_agent_trial(&placed.workload.team, number).await;
    }
}

/// A run of trials that told nothing.
#[derive(Debug, Clone)]
struct Nothing {
    since: Instant,
    since_at: Timestamp,
    tries: u32,
    next: Instant,
    next_at: Timestamp,
    last: String,
    /// What ops were told, or why not, once told.
    ops: Option<String>,
}

/// What this keeper knows of one entry tried before it serves.
#[derive(Debug, Clone, Default)]
struct Entry {
    hash: String,
    number: Option<u64>,
    /// Whether the comments that may record its refusal were read.
    read_back: bool,
    started: Option<Instant>,
    nothing: Option<Nothing>,
    refused: Option<String>,
    told_refused: bool,
    passed: bool,
    /// Whether its trial's Job was ended, before a change over it.
    ended: bool,
}

/// What this keeper knows of the agents tried before they serve, in
/// memory: a restart empties it, and reads a refusal back from its comment.
#[derive(Debug, Default)]
pub struct Serving {
    by: BTreeMap<WorkloadRef, Entry>,
}

/// What the step found, besides a change it opened: the status of each
/// agent tried before it serves, and whether one waits on the door.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub said: BTreeMap<WorkloadRef, String>,
    /// A status that keeps the keeper from idling while a trial is under
    /// way or waits to run again.
    pub waits: Option<Status>,
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Moves each agent tried before it serves one step: its trial, the
    /// change that lets its callers in, or the change that takes it off.
    /// One change at a time.
    pub(crate) async fn serving_trials(
        &self,
        record: &Snapshot,
        platform: &Platform,
        trials: &dyn Trials,
        found: &mut Found,
    ) -> Result<Option<Status>, Error> {
        let trying: Vec<&PlacedAgent> = platform.agents.iter().filter(|a| a.trying).collect();
        if let Ok(mut serving) = self.serving_trial.lock() {
            serving
                .by
                .retain(|w, _| trying.iter().any(|a| &a.workload == w));
        }
        for entry in trying {
            if let Some(status) = self
                .serving_trial(record, platform, trials, entry, found)
                .await?
            {
                return Ok(Some(status));
            }
        }
        Ok(None)
    }

    fn known(&self, w: &WorkloadRef, hash: &str) -> Entry {
        self.serving_trial
            .lock()
            .ok()
            .and_then(|s| s.by.get(w).filter(|e| e.hash == hash).cloned())
            .unwrap_or_else(|| Entry {
                hash: hash.to_owned(),
                ..Entry::default()
            })
    }

    fn keep(&self, w: &WorkloadRef, entry: Entry) {
        if let Ok(mut serving) = self.serving_trial.lock() {
            serving.by.insert(w.clone(), entry);
        }
    }

    async fn serving_trial(
        &self,
        record: &Snapshot,
        platform: &Platform,
        trials: &dyn Trials,
        entry: &PlacedAgent,
        found: &mut Found,
    ) -> Result<Option<Status>, Error> {
        let w = &entry.workload;
        let cluster = &self.cluster;
        let hash = crate::trying::entry_hash(entry);
        let mut known = self.known(w, &hash);
        let file = record
            .workloads
            .get(w)
            .filter(|dir| materialise::accepts_agent(dir))
            .map(|dir| &dir.workload);
        // Its file taken away: it never served, so it comes off at once,
        // its entry and everything of it.
        let Some(file) = file else {
            if !known.ended {
                let form = entry.form();
                end_trial(&self.host, trials, &self.branch_prefix, entry, &form).await;
                known.ended = true;
                self.keep(w, known);
            }
            let branch = take_off_branch(&self.branch_prefix, entry, &hash);
            match self.closed.branch(&self.host, &branch).await? {
                Branch::Open(open) => {
                    found.said.insert(
                        w.clone(),
                        format!(
                            "{NOT_SERVING}, and the record no longer accepts it: Tenir takes it off in #{}",
                            open.change.number
                        ),
                    );
                    return Ok(None);
                }
                Branch::Closed(closed) => {
                    found.said.insert(
                        w.clone(),
                        format!(
                            "{NOT_SERVING}, and the record no longer accepts it: #{}, which takes it off, was closed without a merge; reopen it to take the agent off",
                            closed.change.number
                        ),
                    );
                    return Ok(None);
                }
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
            let mut next = platform.clone();
            next.agents.retain(|a| a != entry);
            let files = execute::platform_files(record, cluster, &self.packs, &next)
                .map_err(Error::Change)?;
            let title = take_off_title(w, cluster);
            let change = crate::branch::open(
                &self.host,
                NewChange {
                    branch,
                    title: title.clone(),
                    body: format!(
                        "The record no longer accepts `{w}` as an agent, and it never served a caller: it was still tried before it serves. So Tenir takes its entry off at once, with its file under `apps/` and the door's routes; the team's session driver deletes its template, which no session but its trial's ever used."
                    ),
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        };
        // A change of its file is placed over it, and tried again: its trial
        // waits for that placement, and its Job ends now.
        if !materialise::agent_placed_as_accepted(entry, file) {
            if !known.ended {
                end_trial(&self.host, trials, &self.branch_prefix, entry, file).await;
                self.keep(
                    w,
                    Entry {
                        hash,
                        ended: true,
                        ..Entry::default()
                    },
                );
            }
            return Ok(None);
        }
        let let_in = let_in_branch(&self.branch_prefix, entry, &hash);
        match self.closed.branch(&self.host, &let_in).await? {
            Branch::Open(open) => {
                found
                    .said
                    .insert(w.clone(), passed_words(open.change.number));
                return Ok(None);
            }
            Branch::Closed(closed) => {
                found.said.insert(
                    w.clone(),
                    format!(
                        "{NOT_SERVING}: its trial passed, and #{0}, which lets its callers in, was closed without a merge; reopen #{0} to let them in",
                        closed.change.number
                    ),
                );
                return Ok(None);
            }
            Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
        }
        if known.passed {
            return self.let_in(record, platform, entry, let_in).await.map(Some);
        }
        let number = match known.number {
            Some(number) => Some(number),
            None => placement_number(&self.host, &self.branch_prefix, entry, file).await,
        };
        let Some(number) = number else {
            found.said.insert(
                w.clone(),
                format!(
                    "{NOT_SERVING}: Tenir cannot find the merged change that placed it, whose number its trial's Job carries, so it is not tried yet"
                ),
            );
            return Ok(None);
        };
        known.number = Some(number);
        // A refusal is recorded by its comment: read back once by a keeper
        // that does not know of it.
        if !known.read_back {
            known.read_back = true;
            let mark = refused_mark(&hash);
            let bot = record.charters.get(cluster).map(|c| &c.bot);
            for change in self.refusal_targets(w, number).await {
                let comments = self.host.comments(&change).await.unwrap_or_default();
                if let Some(said) = comments
                    .iter()
                    .find(|c| c.body.contains(&mark) && bot.is_some_and(|b| b.matches(&c.author)))
                    .and_then(|c| c.body.split("\n\n").nth(1))
                {
                    known.refused = Some(said.to_owned());
                    known.told_refused = true;
                    break;
                }
            }
        }
        if let Some(why) = &known.refused {
            found
                .said
                .insert(w.clone(), refused_words(&crate::draft::hold_line(why)));
            self.keep(w, known);
            return Ok(None);
        }
        // Waits for the door to serve it, and for its driver to read it:
        // what [`Self::served`] says of it stands until then.
        if !self.seen_served(record, w) {
            self.keep(w, known);
            return Ok(None);
        }
        if let Some(nothing) = known
            .nothing
            .as_ref()
            .filter(|n| Instant::now() < n.next && known.started.is_none())
        {
            found.said.insert(w.clone(), nothing_words(nothing));
            found.waits.get_or_insert(Status::Materialising {
                workload: w.to_string(),
                why: nothing_words(nothing),
            });
            self.keep(w, known);
            return Ok(None);
        }
        let declaration = as_declaration(entry, number);
        let Some(ready) = entry.serve.ready.clone() else {
            return Ok(None);
        };
        let size = Size {
            cpu: entry.allocation.cpu.clone(),
            memory: entry.allocation.memory.clone(),
        };
        let Some(run) = trials.agent_trial(&declaration, &hash).await else {
            found.said.insert(
                w.clone(),
                format!("{NOT_SERVING}: this keeper runs no agent's trial"),
            );
            self.keep(w, known);
            return Ok(None);
        };
        let running = |known: &Entry| {
            format!(
                "{NOT_SERVING}: it is tried before it serves, at its accepted size of {} CPU and {}, through the door's candidate route{}",
                size.cpu,
                size.memory,
                known
                    .nothing
                    .as_ref()
                    .map(|n| format!(", for the {} time", nth(n.tries + 1)))
                    .unwrap_or_default()
            )
        };
        let overdue = |known: &Entry| {
            known
                .started
                .is_some_and(|at| at.elapsed() >= self.trial_read_within)
        };
        let verdict = match run {
            AgentRun::NotStarted => {
                if let Err(why) = trials.agent_trial_guard(&w.team).await {
                    Verdict::TellsNothing {
                        why: format!("the trial did not run: {why}."),
                        tried: false,
                    }
                } else {
                    let version =
                        tenir_packs::render::version_name(&entry.image).map_err(Error::Change)?;
                    let image = tenir_packs::render::door::tenir_image(platform, &self.packs);
                    let job = agent_trial::job(&agent_trial::TrialJob {
                        workload: w,
                        number,
                        tenir_image: &image,
                        version: &version,
                        ready: ready.as_str(),
                    });
                    match trials.start_agent_trial(&job, &hash).await {
                        Ok(()) => {
                            eprintln!(
                                "tenir keeper: {w}: tried before it serves, its Job runs the version {version} once, through the door's candidate route"
                            );
                            known.started = Some(Instant::now());
                            found.said.insert(w.clone(), running(&known));
                            found.waits.get_or_insert(Status::Materialising {
                                workload: w.to_string(),
                                why: running(&known),
                            });
                            self.keep(w, known);
                            return Ok(None);
                        }
                        Err(e) => Verdict::TellsNothing {
                            why: format!(
                                "the cluster refused the trial's Job in {}: {}.",
                                tenir_record::agent::runs_namespace(&w.team),
                                crate::draft::shown_within(&e, 300)
                            ),
                            tried: false,
                        },
                    }
                }
            }
            AgentRun::Pending | AgentRun::Running if !overdue(&known) => {
                known.started.get_or_insert_with(Instant::now);
                found.said.insert(w.clone(), running(&known));
                found.waits.get_or_insert(Status::Materialising {
                    workload: w.to_string(),
                    why: running(&known),
                });
                self.keep(w, known);
                return Ok(None);
            }
            AgentRun::Pending | AgentRun::Running => {
                trials.clean_agent_trial(&declaration).await;
                Verdict::TellsNothing {
                    why: format!(
                        "Tenir could not read its result within {} minutes, and ended it.",
                        self.trial_read_within.as_secs() / 60
                    ),
                    tried: true,
                }
            }
            AgentRun::Ended(result) => {
                trials.clean_agent_trial(&declaration).await;
                match result {
                    Ok(seen) => {
                        if let Ok(mut trying) = self.trying.lock() {
                            trying.keep_read(number, seen.clone());
                        }
                        let verdict = agent_trial::judge(&seen, ready.as_str(), &size, &size, &[]);
                        eprintln!(
                            "tenir keeper: {w}: its trial before it serves saw {} answers and ended its session with {:?}: {verdict:?}",
                            seen.answers.len(),
                            seen.ended
                        );
                        verdict
                    }
                    Err(why) => Verdict::TellsNothing { why, tried: true },
                }
            }
        };
        known.started = None;
        match verdict {
            Verdict::Answered(_) => {
                known.passed = true;
                known.nothing = None;
                self.keep(w, known);
                self.let_in(record, platform, entry, let_in).await.map(Some)
            }
            Verdict::Refused(why) => {
                let why = tenir_secrets::filter(&why).text;
                if !known.told_refused {
                    self.refuse_serving(record, entry, number, &hash, &why)
                        .await?;
                    known.told_refused = true;
                }
                found
                    .said
                    .insert(w.clone(), refused_words(&crate::draft::hold_line(&why)));
                known.refused = Some(why);
                known.nothing = None;
                self.keep(w, known);
                Ok(None)
            }
            Verdict::TellsNothing { why, .. } => {
                let now = Instant::now();
                let at = crate::now();
                let mut nothing = known.nothing.take().unwrap_or(Nothing {
                    since: now,
                    since_at: at,
                    tries: 0,
                    next: now,
                    next_at: at,
                    last: String::new(),
                    ops: None,
                });
                nothing.tries += 1;
                let pause = pause(
                    nothing.tries,
                    self.serving_first_pause,
                    self.serving_pause_cap,
                );
                nothing.next = now + pause;
                nothing.next_at = later(at, pause);
                nothing.last = format!("at {at}, it told nothing of the image: {why}");
                if nothing.ops.is_none() && nothing.since.elapsed() >= self.serving_told_after {
                    let line = format!(
                        "{w} is placed on {cluster} and serves no caller: its trials before it serves have told nothing of its image for over {} minutes, since {}. The last, {}",
                        self.serving_told_after.as_secs() / 60,
                        nothing.since_at,
                        nothing.last
                    );
                    let link = self
                        .notifier
                        .as_ref()
                        .map(|n| n.workload(w))
                        .unwrap_or_default();
                    nothing.ops = Some(match self.tell_ops(record, &line, link).await {
                        Ok(()) => "ops are told".to_owned(),
                        Err(crate::served::Untold::Not(why)) => {
                            format!("ops are not told ({why})")
                        }
                        Err(crate::served::Untold::Failed(why)) => {
                            format!("ops are not told: the post failed ({why})")
                        }
                    });
                }
                eprintln!("tenir keeper: {w}: {}", nothing_words(&nothing));
                found.said.insert(w.clone(), nothing_words(&nothing));
                found.waits.get_or_insert(Status::Materialising {
                    workload: w.to_string(),
                    why: nothing_words(&nothing),
                });
                known.nothing = Some(nothing);
                self.keep(w, known);
                Ok(None)
            }
        }
    }

    /// The pull requests a refusal of `w` is said on: its declaration's,
    /// merged, which accepted it, or else the change that placed it.
    async fn refusal_targets(&self, w: &WorkloadRef, placed: u64) -> Vec<ChangeRef> {
        let mut targets = Vec::new();
        if let Ok(Some(found)) = self
            .host
            .find_change(&format!("declare/{}/{}", w.team, w.name))
            .await
            && found.state == State::Merged
        {
            targets.push(found.change);
        }
        targets.push(ChangeRef {
            number: placed,
            branch: String::new(),
        });
        targets
    }

    /// Says once on the pull request that accepted `entry` why its trial
    /// refused its image, and tells ops once.
    async fn refuse_serving(
        &self,
        record: &Snapshot,
        entry: &PlacedAgent,
        number: u64,
        hash: &str,
        why: &str,
    ) -> Result<(), Error> {
        let w = &entry.workload;
        self.say_once(format!(
            "{w}: placed, and serves no caller: its trial refused the image: {}",
            crate::draft::hold_line(why)
        ));
        let why = crate::draft::held_reason(why);
        let target = self
            .refusal_targets(w, number)
            .await
            .into_iter()
            .next()
            .unwrap_or(ChangeRef {
                number,
                branch: String::new(),
            });
        self.host
            .comment(
                &target,
                &format!(
                    "`{w}` is placed on {}, and does not serve its callers: Tenir tried it before it serves, at its accepted size, through the door's candidate route, and the trial refused the image:\n\n{why}\n\n{WHAT_NEXT}\n\n{}",
                    self.cluster,
                    refused_mark(hash)
                ),
            )
            .await?;
        let line = format!(
            "{w} is placed on {} and serves no caller: its trial before it serves refused its image: {}",
            self.cluster,
            crate::draft::hold_line(&why)
        );
        let link = self
            .notifier
            .as_ref()
            .map(|n| n.workload(w))
            .unwrap_or_default();
        let _ = self.tell_ops(record, &line, link).await;
        Ok(())
    }

    /// Opens the change that lets the callers of `entry`, whose trial
    /// passed, in: the mark goes, and nothing else.
    async fn let_in(
        &self,
        record: &Snapshot,
        platform: &Platform,
        entry: &PlacedAgent,
        branch: String,
    ) -> Result<Status, Error> {
        let w = &entry.workload;
        let cluster = &self.cluster;
        let mut next = platform.clone();
        for placed in &mut next.agents {
            if placed == entry {
                placed.trying = false;
            }
        }
        let files =
            execute::platform_files(record, cluster, &self.packs, &next).map_err(Error::Change)?;
        let title = let_in_title(w, cluster);
        let change = crate::branch::open(
            &self.host,
            NewChange {
                branch,
                title: title.clone(),
                body: let_in_body(w),
                files,
            },
        )
        .await?;
        Ok(Status::Opened {
            change: change.number,
            title,
        })
    }
}

/// `n` as the status says the order of a trial: second, third, 4th.
fn nth(n: u32) -> String {
    match n {
        1 => "first".to_owned(),
        2 => "second".to_owned(),
        3 => "third".to_owned(),
        n => format!("{n}th"),
    }
}

/// `at` moved on by `by`.
fn later(at: Timestamp, by: Duration) -> Timestamp {
    let then = at
        .as_jiff()
        .checked_add(jiff::SignedDuration::from_secs(
            i64::try_from(by.as_secs()).unwrap_or(i64::MAX),
        ))
        .unwrap_or(at.as_jiff());
    Timestamp::parse(&then.to_string()).unwrap_or(at)
}

/// What the status says of an agent whose trials told nothing.
fn nothing_words(nothing: &Nothing) -> String {
    let mut words = format!(
        "{NOT_SERVING}: its {} trial before it serves, {}; the next runs at {}",
        nth(nothing.tries),
        nothing.last.trim_end_matches('.'),
        nothing.next_at
    );
    if let Some(ops) = &nothing.ops {
        words.push_str(&format!(
            "; its trials have told nothing since {}, and {ops}",
            nothing.since_at
        ));
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pauses_double_from_a_minute_to_thirty() {
        let minutes: Vec<u64> = (1..=8)
            .map(|n| pause(n, FIRST_PAUSE, PAUSE_CAP).as_secs() / 60)
            .collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 30, 30, 30]);
    }
}
