// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The keeper's side of an agent's proof ([`crate::agent_proof`]).
//!
//! **When.** A placed agent with scenarios is proven once the door serves
//! it, after its callers are let in, and again after each placement of it:
//! a proof names the change that placed what it proved, and counts for that
//! placement alone ([`crate::agent_proof::proves`]), so an agent placed
//! again, with a new image or the same one, is proven again. Not on a schedule: as for a
//! task, a proof runs when what is placed changes. An agent tried before it
//! serves is not proven until its callers are let in; an agent whose file
//! changed since its placement is proven once the change is placed.
//!
//! **A new version** of an agent that serves, placed beside it, is proven
//! before new sessions get it: once its trial passed, its scenarios run in
//! fresh sessions of the new version through its candidate route, and the
//! switch follows only a verdict that keeps it, written under the version's
//! own stem and merged first ([`crate::serving_trial`]). That verdict
//! counts for the version once it serves, so no second proof follows the
//! switch. An earlier version that serves new sessions again, without a
//! trial, keeps the verdict it had, and is proven as the version that
//! serves only when it has none.
//!
//! **The verdict** is a changelog entry of its own,
//! `prove-<team>-<agent>-<digest12>`, which Tenir opens as a pull request
//! and merges alone, as a task's proof. The agent is kept while the latest
//! proof of the placement that serves passed, and unmet when it failed; an
//! unmet proof is said in the agent's status and to its team, and opens no
//! decision: no answer of ops' mends an image, and a first placement's
//! failed proof opens none for a task either.
//!
//! **A proof that tells nothing**, too many of its runs having told
//! nothing for a scenario's share to pass or fail, or its Job not having
//! run or been read, writes no entry. Its status says what it saw, and the
//! proof runs again after a pause that doubles from [`FIRST_PAUSE`] up to
//! [`PAUSE_CAP`]: each run of a proof opens a session and may cost the
//! agent's model its tokens, and a door that does not suspend a session
//! yet answers every proof's suspend the same way.
//!
//! One proof's Job runs at a time for the whole keeper, so that a team's
//! quota, which keeps room for one pod beside its session driver's, holds
//! it. [`Keeper::prove_agent_version`] is the call that proves a named
//! version of an agent through its candidate route, one step each tick.

use std::collections::BTreeMap;
use std::time::Duration;

use tenir_githost::{Gate, GitHost, NewChange};
use tenir_record::changelog::Outcome;
use tenir_record::layout::RecordPath;
use tenir_record::platform::{PlacedAgent, Platform};
use tenir_record::values::{Timestamp, WorkloadRef};
use tenir_record::{Name, Snapshot};

use crate::agent_proof::{self, Plan, Seen, Verdict};
use crate::execute::Checker;
use crate::trial::{ProofRun, Trials};
use crate::{Error, Keeper, RecordSource, Status, execute};

/// The first pause before a proof that told nothing runs again. Each pause
/// after it is twice as long, up to [`PAUSE_CAP`].
pub const FIRST_PAUSE: Duration = Duration::from_secs(2 * 60);

/// The longest pause between two proofs of the same placement that told
/// nothing: 2, 4, 8, 16, 32 and 64 minutes, then every two hours.
pub const PAUSE_CAP: Duration = Duration::from_secs(2 * 60 * 60);

/// Why a proof cannot run with trials that run none.
pub const NO_PROOFS: &str = "this keeper runs no agent's proof";

/// The first words of the status of an agent whose proof runs.
pub const PROVING: &str = "its proof runs";

/// The first words of the status of an agent whose proof waits for another
/// proof's Job to end.
pub const WAITS_FOR: &str = "its proof waits for the proof of";

/// The first words of what the status says when the keeper cannot read
/// whether a proof's Job runs.
pub const CANNOT_TELL: &str = "Tenir cannot tell whether a proof's Job runs";

/// The first words of the status of an agent whose last proof told nothing.
pub const TOLD_NOTHING: &str = "its proof told nothing of the image";

/// What one step of a version's proof came to.
#[derive(Debug, Clone, PartialEq)]
pub enum ProofStep {
    /// Its Job runs: words for the status.
    Going(String),
    /// It waits: to run again after a proof that told nothing, or for
    /// another proof's Job to end, since one runs at a time. Words for the
    /// status; it blocks nothing.
    Waits(String),
    /// It ended with a verdict that keeps the agent or leaves it unmet:
    /// the plan, what its Job saw, and when it started and ended.
    Ended {
        plan: Box<Plan>,
        seen: Box<Seen>,
        opened: Timestamp,
        finished: Timestamp,
        verdict: Verdict,
    },
    /// It cannot run: why.
    NotRun(String),
}

/// What this keeper knows of one version's proof, in memory: a restart
/// empties it, and reads the proof's Job back from the cluster by its key.
#[derive(Debug, Clone, Default)]
struct Memory {
    key: String,
    tag: String,
    started: Option<Timestamp>,
    /// The proofs that told nothing: how many, when the next runs, and what
    /// the last saw.
    nothing: Option<(u32, Timestamp, String)>,
    /// Its end, kept until the version is no longer placed.
    ended: Option<ProofStep>,
    /// Whether the team was told that the proof keeps telling nothing, once
    /// its pause reached its longest.
    told: bool,
}

/// What this keeper knows of the proofs under way, by agent and version,
/// and of the change that placed each agent's entry, by the entry's hash.
#[derive(Debug, Default)]
pub struct Proving {
    by: BTreeMap<(WorkloadRef, Name), Memory>,
    /// The change that placed each agent's entry, by the entry's hash, and
    /// whether that change gave new sessions an earlier version again.
    placed: BTreeMap<WorkloadRef, (String, Option<u64>, bool)>,
    /// The refusal of each agent's plan the team was told of, so that it is
    /// told once.
    refused: BTreeMap<WorkloadRef, String>,
}

/// A pause as words: hours, or minutes under an hour.
fn hours(pause: Duration) -> String {
    let minutes = pause.as_secs() / 60;
    match minutes {
        60 => "hour".to_owned(),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}

/// The teams with an agent placed, each once.
fn teams(platform: &Platform) -> Vec<Name> {
    let mut teams: Vec<Name> = platform
        .agents
        .iter()
        .map(|a| a.workload.team.clone())
        .collect();
    teams.sort();
    teams.dedup();
    teams
}

/// `at` moved on by `by`.
fn later(at: &Timestamp, by: Duration) -> Timestamp {
    jiff::SignedDuration::try_from(by)
        .ok()
        .and_then(|by| at.as_jiff().checked_add(by).ok())
        .map(|t| Timestamp::from_jiff(jiff::Timestamp::from_second(t.as_second()).unwrap_or(t)))
        .unwrap_or(*at)
}

/// The pause after the `tries`th proof that told nothing.
fn pause(tries: u32, first: Duration, cap: Duration) -> Duration {
    first
        .saturating_mul(1u32 << tries.saturating_sub(1).min(16))
        .min(cap)
}

/// The branch of the change that brings the proof of `entry`, placed by the
/// change `placed`: one for each placement of each image. Its name reads as
/// every branch about one workload does, `prove/<team>/<agent>-<suffix>`,
/// with one suffix, `<digest12>p<change>`, so that the keeper's clean-up of
/// its leftover changes finds the agent it proves.
pub(crate) fn branch(prefix: &str, entry: &PlacedAgent, placed: Option<u64>) -> String {
    format!(
        "{prefix}prove/{}/{}-{}{}p{}",
        entry.workload.team,
        entry.workload.name,
        crate::checks::scenario::short(&entry.image),
        agent_proof::version_tag(entry).unwrap_or_default(),
        placed.unwrap_or(0)
    )
}

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: Checker + Sync,
{
    fn proof_memory(&self, w: &WorkloadRef, version: &Name, key: &str) -> Memory {
        self.proving
            .lock()
            .ok()
            .and_then(|p| p.by.get(&(w.clone(), version.clone())).cloned())
            .filter(|m| m.key == key)
            .unwrap_or_else(|| Memory {
                key: key.to_owned(),
                tag: agent_proof::tag(self.serving_now().as_jiff()),
                ..Memory::default()
            })
    }

    fn keep_proof(&self, w: &WorkloadRef, version: &Name, memory: Memory) {
        if let Ok(mut p) = self.proving.lock() {
            p.by.insert((w.clone(), version.clone()), memory);
        }
    }

    /// One step of the proof of `version` of the agent `entry`, a version
    /// placed and served, through its candidate route: its Job started,
    /// read, or found ended. `placement` tells this placement of the
    /// version from another, such as the number of the change that placed
    /// it. The same plan of the same version and placement is the same
    /// proof: a keeper that restarts reads its Job back. Its end is kept
    /// until the version is no longer placed, and given again at each call.
    pub async fn prove_agent_version(
        &self,
        record: &Snapshot,
        platform: &Platform,
        trials: &dyn Trials,
        entry: &PlacedAgent,
        version: &Name,
        placement: &str,
    ) -> Result<ProofStep, Error> {
        let w = &entry.workload;
        if !trials.runs_proofs() {
            return Ok(ProofStep::NotRun(NO_PROOFS.to_owned()));
        }
        let Some(dir) = record.workloads.get(w) else {
            return Ok(ProofStep::NotRun(format!("{w} has no file in the record")));
        };
        let now = self.serving_now();
        let placed = placement;
        let plan = match agent_proof::plan(entry, dir, "") {
            Ok(plan) => plan,
            Err(why) => return Ok(ProofStep::NotRun(why)),
        };
        let key = plan.key(version, placed);
        let mut memory = self.proof_memory(w, version, &key);
        if let Some(ended) = &memory.ended {
            return Ok(ended.clone());
        }
        let plan = Plan {
            tag: memory.tag.clone(),
            ..plan
        };
        if let Some((_, next, last)) = &memory.nothing
            && now.as_jiff() < next.as_jiff()
            && memory.started.is_none()
        {
            return Ok(ProofStep::Waits(format!(
                "{TOLD_NOTHING} {last}; the next runs at {next}"
            )));
        }
        let Some(run) = trials.agent_proof(w, version, &key).await else {
            return Ok(ProofStep::NotRun(NO_PROOFS.to_owned()));
        };
        // What the status says while the Job runs: its sessions, and how
        // long it has run, so that the words move on while it runs.
        // What the status says while the Job runs: words that stay the same
        // while it runs; how long it has run goes in the tick's status alone
        // ([`Self::agent_proofs`]). The version's name, which
        // two agents on one image share: it is said as this agent's.
        let running = |_: &Timestamp| {
            let runs: u32 = plan.scenarios.iter().map(|s| s.runs).sum();
            let resume = if plan.resume.is_some() {
                " and the resume check"
            } else {
                ""
            };
            format!(
                "{PROVING}: up to {runs} runs of its scenarios{resume}, each in a fresh session of {w} at its version {version}, opened one at a time through the door's candidate route as {}; its Job stops after {} s at the latest",
                tenir_record::agent::SCENARIO_ACCOUNT,
                agent_proof::JOB_DEADLINE_SECONDS
            )
        };
        let overdue = |memory: &Memory| {
            memory.started.as_ref().is_some_and(|at| {
                now.as_jiff() > later(at, agent_proof::PROOF_READ_WITHIN).as_jiff()
            })
        };
        let told_nothing = match run {
            ProofRun::NotStarted => {
                // One proof's Job at a time, for the whole platform: the
                // team's quota keeps room for one pod beside its driver's.
                let others = match self.slot_holders(platform, trials).await {
                    Ok(others) => others,
                    Err(why) => {
                        return Ok(ProofStep::Waits(format!(
                            "{CANNOT_TELL}, so none starts now: {why}"
                        )));
                    }
                };
                if let Some((other, at)) = others.iter().find(|(o, v)| !(o == w && v == version)) {
                    return Ok(ProofStep::Waits(format!(
                        "{WAITS_FOR} {other} at {at} to end: one proof's Job runs at a time"
                    )));
                }
                match trials.agent_trial_guard(&w.team).await {
                    Err(why) => format!("at {now}, its Job did not run: {why}"),
                    Ok(()) => {
                        let image = tenir_packs::render::door::tenir_image(platform, &self.packs);
                        let job = agent_proof::job(&agent_proof::ProofJob {
                            workload: w,
                            tenir_image: &image,
                            version,
                            plan: &plan,
                        });
                        match trials.start_agent_proof(&job, &key).await {
                            Ok(()) => {
                                let words = running(&now);
                                eprintln!("tenir keeper: {w}: {words}");
                                memory.started = Some(now);
                                self.keep_proof(w, version, memory);
                                return Ok(ProofStep::Going(words));
                            }
                            Err(e) => format!(
                                "at {now}, the cluster refused its Job in {}: {}",
                                tenir_record::agent::runs_namespace(&w.team),
                                crate::draft::shown_within(&e, 300)
                            ),
                        }
                    }
                }
            }
            ProofRun::Pending | ProofRun::Running if !overdue(&memory) => {
                let words = running(memory.started.get_or_insert(now));
                self.keep_proof(w, version, memory);
                return Ok(ProofStep::Going(words));
            }
            ProofRun::Pending | ProofRun::Running => {
                trials.clean_agent_proof(w, version).await;
                format!(
                    "at {now}, Tenir could not read its result within {} minutes, and ended its Job",
                    agent_proof::PROOF_READ_WITHIN.as_secs() / 60
                )
            }
            ProofRun::Ended(Err(why)) => {
                trials.clean_agent_proof(w, version).await;
                format!("at {now}, {why}")
            }
            ProofRun::Ended(Ok(seen)) => {
                trials.clean_agent_proof(w, version).await;
                let verdict = agent_proof::verdict(&plan, &seen);
                eprintln!(
                    "tenir keeper: {w}: its proof of its version {version} came to {verdict:?}"
                );
                match verdict {
                    Verdict::TellsNothing(why) => format!("at {now}: {why}"),
                    verdict => {
                        let opened = memory.started.unwrap_or(now);
                        let ended = ProofStep::Ended {
                            plan: Box::new(plan),
                            seen: Box::new(seen),
                            opened,
                            finished: now,
                            verdict,
                        };
                        memory.ended = Some(ended.clone());
                        memory.started = None;
                        self.keep_proof(w, version, memory);
                        return Ok(ended);
                    }
                }
            }
        };
        let tries = memory.nothing.as_ref().map_or(0, |(t, _, _)| *t) + 1;
        let paused = pause(tries, self.proof_first_pause, self.proof_pause_cap);
        let next = later(&now, paused);
        eprintln!("tenir keeper: {w}: {TOLD_NOTHING} {told_nothing}; the next runs at {next}");
        let mut words = format!("{TOLD_NOTHING} {told_nothing}; the next runs at {next}");
        // Once its pause is at its longest, the team is told, once: the
        // proof keeps telling nothing, and Tenir keeps trying.
        if paused >= self.proof_pause_cap && !memory.told {
            memory.told = true;
            let line = format!(
                "{w}'s proof keeps telling nothing of its image, {tries} times in a row: the last, {told_nothing}. Tenir keeps trying it every {}",
                hours(self.proof_pause_cap)
            );
            let link = self
                .notifier
                .as_ref()
                .map(|n| n.workload(w))
                .unwrap_or_default();
            self.tell(
                record,
                &tenir_record::Crew::Team(w.team.clone()),
                &line,
                link,
            )
            .await;
            words.push_str("; its team is told");
        }
        memory.nothing = Some((tries, next, told_nothing));
        memory.started = None;
        // A new proof gets new sessions.
        memory.tag = agent_proof::tag(now.as_jiff());
        self.keep_proof(w, version, memory);
        Ok(ProofStep::Waits(words))
    }

    /// Moves the proof of each placed agent that has scenarios and no proof
    /// of its placement on: its change merged when Tenir's and passed, or
    /// its proof run one step, its entry written once it ends. The change
    /// it opens or merges, if any; what it says of each agent in `said`;
    /// and in `going`, a status that keeps the keeper from idling while a
    /// proof's Job runs. A proof that waits to run again keeps nothing
    /// from idling, and holds no other agent's proof back.
    pub(crate) async fn agent_proofs(
        &self,
        record: &Snapshot,
        platform: &Platform,
        trials: &dyn Trials,
        said: &mut BTreeMap<WorkloadRef, String>,
        going: &mut Option<Status>,
    ) -> Result<Option<Status>, Error> {
        let cluster = &self.cluster;
        let Some(charter) = record.charters.get(cluster) else {
            return Ok(None);
        };
        if !trials.runs_proofs() {
            return Ok(None);
        }
        // The proofs of an agent no longer placed are forgotten; a version
        // proven beside the one that serves keeps its memory, by its key.
        if let Ok(mut p) = self.proving.lock() {
            p.by.retain(|(w, _), _| platform.agents.iter().any(|a| &a.workload == w));
            p.placed
                .retain(|w, _| platform.agents.iter().any(|a| &a.workload == w));
        }
        // A proof's Job that runs keeps the keeper from idling, whichever
        // version it proves.
        if let Some((w, version)) = self
            .slot_holders(platform, trials)
            .await
            .unwrap_or_default()
            .first()
        {
            *going = Some(Status::Proving {
                workload: w.to_string(),
                why: format!("{PROVING}: its Job proves {version}"),
            });
        }
        // The first proof change that waits for its gate, said when the
        // step opens nothing else.
        let mut waiting: Option<Status> = None;
        let mut say = |w: &WorkloadRef, words: String| {
            said.entry(w.clone())
                .and_modify(|s| {
                    if !s.contains(&words) {
                        s.push_str("; ");
                        s.push_str(&words);
                    }
                })
                .or_insert(words);
        };
        for entry in platform
            .agents
            .iter()
            .filter(|a| a.trial.is_none() && !a.trying)
        {
            let w = &entry.workload;
            let Some(dir) = record
                .workloads
                .get(w)
                .filter(|d| crate::materialise::accepts_agent(d) && !d.scenarios.is_empty())
            else {
                continue;
            };
            if !crate::materialise::agent_placed_as_accepted(entry, &dir.workload)
                || !self.seen_served(record, w)
            {
                continue;
            }
            let (placed, back) = self.placed_by(entry, &dir.workload).await;
            let latest = agent_proof::proof(record, cluster, entry);
            if latest.is_some_and(|p| agent_proof::proves(p, placed)) {
                continue;
            }
            // An earlier version that serves new sessions again, without a
            // trial, is not proven again either while its verdict stands:
            // its name stayed live since that verdict, so no other form had
            // it. One that has none is proven now, as the version that
            // serves.
            if back && latest.is_some() {
                continue;
            }
            let branch = branch(&self.branch_prefix, entry, placed);
            match self.closed.branch(&self.host, &branch).await? {
                crate::branch::Branch::Free
                | crate::branch::Branch::Orphan
                | crate::branch::Branch::Merged(_) => {}
                crate::branch::Branch::Open(found) => {
                    if found.gate == Gate::Passed && charter.bot.matches(&found.author) {
                        let revision = self.host.merge(&found.change).await?;
                        return Ok(Some(Status::Merged {
                            change: found.change.number,
                            revision: revision.0,
                        }));
                    }
                    // A change that waits for its gate, or that the gate
                    // refused, is said for its agent; the other agents'
                    // proofs go on.
                    let words = match &found.gate {
                        Gate::Failed { summary } => format!(
                            "#{}, which brings its proof, failed its gate: {}",
                            found.change.number,
                            crate::draft::shown_within(summary, 300)
                        ),
                        _ => format!("its proof waits in #{} for the gate", found.change.number),
                    };
                    say(w, words);
                    waiting.get_or_insert(Status::Waiting {
                        change: found.change.number,
                        title: found.title,
                        gate: found.gate,
                    });
                    continue;
                }
                // What a person closed stays closed.
                crate::branch::Branch::Closed(closed) => {
                    say(
                        w,
                        format!(
                            "#{}, which brings its proof, was closed without a merge; reopen it to keep the proof",
                            closed.change.number
                        ),
                    );
                    continue;
                }
            }
            // The version that serves, as the record names it: a version
            // beside it is not proven as this one.
            let version = entry.version_name().map_err(Error::Change)?;
            let placement = placed.map(|n| format!("#{n}")).unwrap_or_default();
            match self
                .prove_agent_version(record, platform, trials, entry, &version, &placement)
                .await?
            {
                // A keeper whose trials run no proof, as in tests, says
                // nothing of it.
                ProofStep::NotRun(why) if why == NO_PROOFS => {}
                ProofStep::NotRun(why) => {
                    // A plan its Job cannot fit leaves the agent unmet until
                    // its file changes: its team is told, once, with what
                    // would fit.
                    if why.starts_with(agent_proof::DOES_NOT_FIT) {
                        let told = self
                            .proving
                            .lock()
                            .ok()
                            .and_then(|p| p.refused.get(w).cloned());
                        if told.as_deref() != Some(why.as_str()) {
                            let line = format!("{w}'s proof cannot run, so it stays unmet: {why}");
                            let link = self
                                .notifier
                                .as_ref()
                                .map(|n| n.workload(w))
                                .unwrap_or_default();
                            self.tell(
                                record,
                                &tenir_record::Crew::Team(w.team.clone()),
                                &line,
                                link,
                            )
                            .await;
                            if let Ok(mut p) = self.proving.lock() {
                                p.refused.insert(w.clone(), why.clone());
                            }
                        }
                    }
                    say(w, format!("its proof cannot run: {why}"));
                }
                ProofStep::Going(words) => {
                    say(w, words.clone());
                    // How long it has run, in the tick's status alone: its
                    // words move on while the Job runs, and nothing compares
                    // or posts them.
                    let ran = self
                        .proving
                        .lock()
                        .ok()
                        .and_then(|p| {
                            p.by.get(&(w.clone(), version.clone()))
                                .and_then(|m| m.started)
                        })
                        .map_or(0, |at| {
                            (self.serving_now().as_jiff().as_second() - at.as_jiff().as_second())
                                .max(0)
                        });
                    *going = Some(Status::Proving {
                        workload: w.to_string(),
                        why: format!("{words}; it has run {ran} s"),
                    });
                }
                ProofStep::Waits(words) => say(w, words),
                ProofStep::Ended {
                    plan,
                    seen,
                    opened,
                    finished,
                    ..
                } => {
                    let proof = agent_proof::evidence(
                        entry, placed, charter, &plan, &seen, opened, finished,
                    );
                    return self
                        .open_proof(record, entry, branch, &proof, None)
                        .await
                        .map(Some);
                }
            }
        }
        Ok(waiting)
    }

    /// Whether this keeper knows of a proof of `entry`'s version.
    pub(crate) fn proof_known(&self, entry: &PlacedAgent) -> bool {
        let Ok(version) = entry.version_name() else {
            return false;
        };
        self.proving
            .lock()
            .is_ok_and(|p| p.by.contains_key(&(entry.workload.clone(), version)))
    }

    /// Ends the proof of `entry`, a version placed beside the one that
    /// serves, once something is placed over it or its file goes: its Job
    /// is deleted, so that it holds neither the platform's one place for
    /// proofs nor room from the agent's `atOnce`, and never reaches the
    /// candidate route of a version placed over it under the same name; and
    /// what this keeper knew of it goes.
    pub(crate) async fn end_proof(&self, trials: &dyn Trials, entry: &PlacedAgent) {
        let Ok(version) = entry.version_name() else {
            return;
        };
        if let Ok(mut p) = self.proving.lock() {
            p.by.remove(&(entry.workload.clone(), version.clone()));
        }
        if trials.runs_proofs() {
            trials.clean_agent_proof(&entry.workload, &version).await;
        }
    }

    /// The proof Jobs that hold the platform's one place: those that have
    /// not ended, carry the proof's annotation, and prove a version that is
    /// placed or one this keeper proves through
    /// [`Self::prove_agent_version`]. A labelled Job without the annotation
    /// is no proof of the keeper's, and holds nothing; a proof Job of a
    /// version no longer placed nor proven is deleted, not waited for. Why
    /// the Jobs cannot be read, when they cannot: then no proof starts.
    async fn slot_holders(
        &self,
        platform: &Platform,
        trials: &dyn Trials,
    ) -> Result<Vec<(WorkloadRef, Name)>, String> {
        let jobs = trials.running_proofs(&teams(platform)).await?;
        let proven: Vec<(WorkloadRef, Name)> = self
            .proving
            .lock()
            .map(|p| p.by.keys().cloned().collect())
            .unwrap_or_default();
        let mut holders = Vec::new();
        for job in jobs.into_iter().filter(|j| j.proof.is_some()) {
            // A version placed beside the one that serves is proven before
            // new sessions get it: its Job holds the place as the serving
            // version's does.
            let placed = platform.agents.iter().any(|a| {
                a.workload == job.workload
                    && (a.version_name().is_ok_and(|v| v == job.version)
                        || a.next
                            .as_deref()
                            .is_some_and(|n| n.version_name().is_ok_and(|v| v == job.version)))
            });
            let pair = (job.workload, job.version);
            if placed || proven.contains(&pair) {
                holders.push(pair);
            } else {
                eprintln!(
                    "tenir keeper: {}: the proof's Job of {}, a version no longer placed, is deleted",
                    pair.0, pair.1
                );
                trials.clean_agent_proof(&pair.0, &pair.1).await;
            }
        }
        Ok(holders)
    }

    /// The number of the change that placed `entry`, whose accepted file is
    /// `file`: the change that placed it again, the change that placed it
    /// beside the version that served then, or its first placement; and
    /// whether that change gave new sessions an earlier version again.
    /// Asked of the host once for each entry, and kept; `None` for an entry
    /// that came onto main by no change of this keeper's.
    async fn placed_by(
        &self,
        entry: &PlacedAgent,
        file: &tenir_record::workload::Workload,
    ) -> (Option<u64>, bool) {
        let hash = crate::trying::entry_hash(entry);
        if let Some(found) = self.proving.lock().ok().and_then(|p| {
            p.placed
                .get(&entry.workload)
                .filter(|(h, ..)| *h == hash)
                .map(|(_, n, back)| (*n, *back))
        }) {
            return found;
        }
        let number = crate::serving_trial::placement(&self.host, &self.branch_prefix, entry, file)
            .await
            .map(|(number, _)| number);
        let back = match (number, entry.version_name()) {
            (Some(number), Ok(version)) => self
                .host
                .find_change(&crate::materialise::again_branch(
                    &self.branch_prefix,
                    entry,
                ))
                .await
                .ok()
                .flatten()
                .is_some_and(|found| {
                    found.change.number == number
                        && found.title
                            == crate::materialise::back_title(
                                &entry.workload,
                                version.as_str(),
                                &self.cluster,
                            )
                }),
            _ => false,
        };
        if let Ok(mut p) = self.proving.lock() {
            p.placed
                .insert(entry.workload.clone(), (hash, number, back));
        }
        (number, back)
    }

    /// Opens the change that brings `proof`, the entry of `entry`'s proof,
    /// and tells the team when it leaves the agent unmet. `beside` is the
    /// version that serves when `entry` is a version placed beside it, whose
    /// failed proof leaves that version serving and the agent as it was,
    /// and whether to tell the team of a failure: once for a placement, not
    /// at each daily try.
    pub(crate) async fn open_proof(
        &self,
        record: &Snapshot,
        entry: &PlacedAgent,
        branch: String,
        proof: &tenir_record::ChangelogEntry,
        beside: Option<(&str, bool)>,
    ) -> Result<Status, Error> {
        let cluster = &self.cluster;
        let w = &entry.workload;
        let stem = agent_proof::stem(entry);
        let id = execute::entry_id(record, cluster, &stem);
        let path = RecordPath::ChangelogEntry {
            cluster: cluster.clone(),
            entry: id,
        }
        .to_string();
        let text = serde_saphyr::to_string(proof).map_err(|e| Error::Change(e.to_string()))?;
        let kept = proof.outcome == Some(Outcome::Done);
        let title = format!(
            "{w} {} its scenarios on {cluster}",
            if kept { "passes" } else { "fails" }
        );
        let opening = match beside {
            Some((serving, _)) => format!(
                "Tenir ran the scenarios of `{w}`'s new version {}, at `{}`, placed beside its version {serving}, each run in a fresh session of the new version through the door's candidate route, before new sessions get it. {}",
                entry
                    .version_name()
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
                entry.image,
                if kept {
                    "It passed: once this merges, Tenir gives the new version to new sessions by a change of its own."
                } else {
                    "It failed: the new version stays beside and serves nobody, and the version that serves goes on serving every caller, with its own verdict."
                }
            ),
            None => format!(
                "Tenir ran the scenarios of `{w}` at `{}`, each run in a fresh session of the version through the door's candidate route.",
                entry.image
            ),
        };
        let body = std::iter::once(opening)
            .chain(proof.steps.iter().map(|s| format!("- {}", s.summary)))
            .collect::<Vec<_>>()
            .join("\n");
        let change = crate::branch::open(
            &self.host,
            NewChange {
                branch,
                title: title.clone(),
                body,
                files: [(path, Some(text.into_bytes()))].into(),
            },
        )
        .await?;
        if !kept && beside.is_none_or(|(_, tell)| tell) {
            let line = match beside {
                Some((serving, _)) => format!(
                    "{w}'s new version {} does not serve: its scenarios failed at {} before new sessions got it: {}. Its version {serving} goes on serving every caller.",
                    entry
                        .version_name()
                        .map(|n| n.to_string())
                        .unwrap_or_default(),
                    crate::checks::scenario::short(&entry.image),
                    agent_proof::proof_words(proof)
                ),
                None => format!(
                    "{w} is unmet: its scenarios failed at {}: {}",
                    crate::checks::scenario::short(&entry.image),
                    agent_proof::proof_words(proof)
                ),
            };
            let link = self
                .notifier
                .as_ref()
                .map(|n| n.workload(w))
                .unwrap_or_default();
            self.tell(
                record,
                &tenir_record::Crew::Team(w.team.clone()),
                &line,
                link,
            )
            .await;
        }
        Ok(Status::Opened {
            change: change.number,
            title,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pauses_double_from_two_minutes_to_two_hours() {
        let p = |n| pause(n, FIRST_PAUSE, PAUSE_CAP).as_secs() / 60;
        assert_eq!(
            [p(1), p(2), p(3), p(6), p(7), p(30)],
            [2, 4, 8, 64, 120, 120]
        );
    }
}
