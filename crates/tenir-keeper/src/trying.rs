// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How the keeper moves a declared agent's trial on ([`crate::agent_trial`]
//! has what it measures and its rules).
//!
//! A declaration alone never asks ops for anything: it installs no
//! platform, sizes no pool and creates no object of a team. So Tenir tries a
//! declared image before its card only where the trial needs nothing a
//! person must approve:
//!
//! - the platform for agents is built: Agent Substrate, the worker pool and
//!   the door are installed, and none of them waits for a change;
//! - the team has its objects on the cluster: an agent of the team is
//!   placed, with its session driver and its scenario and trial accounts;
//! - the charter names a registry, where the image was staged: the gate
//!   refuses a trial's entry on a cluster whose charter names none;
//! - the charter lets Tenir place the trial's draft version alone;
//! - the worker pool, as it is, has room for the one session: the pool
//!   keeps the charter's draft allocation for drafts, and the trial runs at
//!   it;
//! - the guard that lets the keeper start only the trial's own Job in the
//!   team's runs namespace is on the cluster.
//!
//! Where one of them does not hold, no trial runs, and the card says that
//! the image was not tried and which of them was missing.
//!
//! Where they hold:
//!
//! 1. Tenir places the trial's entry, the draft version, in a change of its
//!    own, which it merges alone.
//! 2. Once the door serves the draft version and the team's driver has read
//!    its file, the keeper starts the trial's Job, and reads its line once
//!    it ends.
//! 3. The card says what the trial found: the image answered, with its
//!    start or without, or the trial told nothing, or it did not reach the
//!    agent or found no worker with room. An image the trial refuses, for
//!    its ready path's own answer other than 200 or a session that never
//!    came up, gets no card: the owner reads why.
//! 4. Once the result is read, whatever it is, Tenir takes the draft version
//!    off again, in a change of its own: its entry, and with it its file, its
//!    route at the door and its template, and the trial's Job. A trial whose
//!    result cannot be read within [`crate::Keeper::trial_read_within`] of
//!    its draft version's placement is ended the same way, and the card says
//!    so. A declaration that is closed or accepted ends its trial at once.
//!
//! What the keeper knows of a trial is read again from the record and the
//! pull requests on every tick: a keeper that restarts runs no head twice.
//! A head with a card or a refusal is not tried again; a card made again,
//! when main moved in what it reads, carries a pass with a measured start of
//! an earlier card of the same entry and runs none, and runs the trial again
//! otherwise; a trial's entry that no open declaration is trying comes off.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use tenir_githost::{ChangeRef, ChangeStatus, Comment, GitHost, NewChange};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::platform::{PlacedAgent, Platform};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

use crate::agent_trial::{self, Outcome, Size, Start, Verdict};
use crate::branch::Branch;
use crate::declare::{self, Declaration};
use crate::draft::{self, AgentDraft, Found, Trialled};
use crate::execute::Checker;
use crate::trial::{AgentRun, Trials};
use crate::{Error, Keeper, RecordSource, Status, execute, materialise};

/// What the declared agents' trials need, as the drafting found it.
#[derive(Debug, Default)]
pub(crate) struct Trying {
    /// The pull requests open on this tick.
    open: BTreeSet<u64>,
    /// The entries to place, by agent: the declaration and the entry.
    wants: BTreeMap<WorkloadRef, (u64, PlacedAgent)>,
    /// The entries a declaration is trying on this tick: placed, and its
    /// result not read yet.
    tried: BTreeSet<(WorkloadRef, String)>,
    /// What the last tick that drafted every declaration wanted and tried:
    /// a trial's entry outside it comes off. `None` until one has.
    kept: Option<BTreeSet<(WorkloadRef, String)>>,
    /// The pull requests open on that tick.
    kept_open: BTreeSet<u64>,
    /// When this keeper first saw each trial's entry placed, by declaration
    /// and entry.
    placed_seen: BTreeMap<(u64, String), Instant>,
    /// Whether main moved in what a card reads, by declaration, the main
    /// the card was made on and main now: read once for each.
    moved: BTreeMap<(u64, String, String), bool>,
    /// What the trial of a head found whose card the Git host refused, by
    /// declaration: the card is posted again with it, and no new trial runs.
    cards_refused: BTreeMap<u64, (tenir_githost::Revision, Option<Box<Trialled>>)>,
    /// When this keeper first wanted each trial's draft version placed, by
    /// declaration and entry.
    wanted_since: BTreeMap<(u64, String), Instant>,
    /// The changes that take a trial's draft version off that a person
    /// closed, by agent, as the last look at the platform found them.
    end_closed: BTreeMap<WorkloadRef, u64>,
    /// What the trials' Jobs printed, as the keeper read it, by declaration:
    /// the last [`READ_KEPT`] of them.
    pub read: Vec<(u64, agent_trial::Seen)>,
}

/// How many of the trials' lines the keeper keeps for its readers.
const READ_KEPT: usize = 20;

impl Trying {
    /// Keeps what a trial's Job printed, by the number its Job carries, for
    /// the keeper's readers: the last [`READ_KEPT`].
    pub fn keep_read(&mut self, number: u64, seen: agent_trial::Seen) {
        self.read.push((number, seen));
        let over = self.read.len().saturating_sub(READ_KEPT);
        self.read.drain(..over);
    }

    pub fn start_tick(&mut self) {
        self.open.clear();
        self.wants.clear();
        self.tried.clear();
    }

    /// The Git host refused the card of `head` on `number`, which carried
    /// what its trial found.
    pub fn card_refused(
        &mut self,
        number: u64,
        head: &tenir_githost::Revision,
        trialled: Option<Box<Trialled>>,
    ) {
        self.cards_refused.insert(number, (head.clone(), trialled));
    }

    /// The card of `number` is posted.
    pub fn card_posted(&mut self, number: u64) {
        self.cards_refused.remove(&number);
    }

    /// What the trial of `head` on `number` found, when the host refused
    /// its card: `Some(None)` for a card with no trial.
    pub fn refused_card(
        &self,
        number: u64,
        head: &tenir_githost::Revision,
    ) -> Option<Option<Box<Trialled>>> {
        self.cards_refused
            .get(&number)
            .filter(|(h, _)| h == head)
            .map(|(_, t)| t.clone())
    }

    /// Whether main moved in what a card reads, when it was read already.
    pub fn moved(&self, key: &(u64, String, String)) -> Option<bool> {
        self.moved.get(key).copied()
    }

    pub fn saw_moved(&mut self, key: (u64, String, String), moved: bool) {
        self.moved.insert(key, moved);
    }

    /// A pull request open on this tick, whatever it is.
    pub fn seen_open(&mut self, number: u64) {
        self.open.insert(number);
    }

    /// The end of a tick that drafted every declaration: what it wanted and
    /// tried is what stays.
    pub fn end_tick(&mut self) {
        let mut kept = self.tried.clone();
        kept.extend(
            self.wants
                .iter()
                .map(|(w, (_, entry))| (w.clone(), entry_hash(entry))),
        );
        self.kept = Some(kept);
        self.kept_open.clone_from(&self.open);
        let open = self.open.clone();
        self.placed_seen
            .retain(|(number, _), _| open.contains(number));
        self.wanted_since
            .retain(|(number, _), _| open.contains(number));
        self.cards_refused.retain(|number, _| open.contains(number));
        self.moved.retain(|(number, _, _), _| open.contains(number));
    }
}

/// What a declared agent's trial leads to on this tick.
pub(crate) enum Step {
    /// It goes on: nothing to post yet.
    Waits,
    /// The card, with what the trial found; `None` where Tenir runs no
    /// trial of it at all.
    Card(Option<Box<Trialled>>),
    /// The trial refused the image, and said why on its pull request.
    Refused,
    /// The draft is held, for this reason.
    Held(String),
}

/// What [`Keeper::agent_trial_step`] reads.
pub(crate) struct Ask<'a> {
    pub main: &'a Snapshot,
    pub dir: &'a WorkloadDir,
    pub workload: &'a WorkloadRef,
    pub status: &'a ChangeStatus,
    pub comments: &'a [Comment],
    pub charter: &'a Charter,
    pub declaration: &'a Declaration,
    pub found: &'a Found,
    pub agent: &'a AgentDraft,
    pub trials: &'a dyn Trials,
}

/// The hash of a trial's entry, which names its branch and its Job: a new
/// draft is a new trial.
pub(crate) fn entry_hash(entry: &PlacedAgent) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(entry).unwrap_or_default();
    Sha256::digest(&bytes)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The key of a trial's run, which a card's mark of it carries: its
/// entry, which holds the staged image, its ready path and what the trial
/// runs with, and the image the declaration names, so that an image
/// declared after the card gets a trial of its own even where it stages to
/// the same digest.
pub(crate) fn run_key(entry: &PlacedAgent, declared_image: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut bytes = serde_json::to_vec(entry).unwrap_or_default();
    bytes.push(0);
    bytes.extend_from_slice(declared_image.as_bytes());
    Sha256::digest(&bytes)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What the card of an agent drafted with no trial says of it, when the
/// agent is placed already: its new version, once accepted, is placed beside
/// the version that serves and tried there.
pub(crate) fn no_trial_note(
    main: &Snapshot,
    cluster: &Name,
    workload: &WorkloadRef,
) -> Option<String> {
    main.platforms
        .get(cluster)
        .is_some_and(|p| {
            p.agents
                .iter()
                .any(|a| &a.workload == workload && a.trial.is_none())
        })
        .then(|| {
            format!("Tenir runs no trial of `{workload}` before its card: it is placed already, and once accepted its new version is placed beside the version that serves and tried there before it serves anyone.")
        })
}

/// The mark of a comment Tenir makes about a declared agent's trial: the
/// head, the kind and a hash of the words without their digits, so each
/// head is told each reason once.
fn trial_mark(head: &tenir_githost::Revision, kind: &str, reason: &str) -> String {
    use sha2::{Digest, Sha256};
    let words: String = reason.chars().filter(|c| !c.is_ascii_digit()).collect();
    let hash: String = Sha256::digest(words.as_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("<!-- tenir:declaration {kind} {} {hash} -->", head.0)
}

/// Whether Tenir refused the image of `head` on this pull request: its
/// refusal is the record of it, so a keeper that restarts tries that head
/// no more.
pub(crate) fn refused_on(
    comments: &[Comment],
    charter: &Charter,
    head: &tenir_githost::Revision,
) -> bool {
    declare::marked(comments, charter, &trial_mark(head, "refused", ""))
}

/// What the gate refuses of the record `all`, main with a trial's entry
/// placed, besides the verdict the keeper asks for, and that record. The
/// gate fails a change whose record does not read, and holds a trial's
/// entry to its own rules, which the verdict does not judge. Only the
/// errors the entry brings count: main's own are not its, at whatever
/// index the entry moved them to.
pub(crate) fn gate_refuses(
    main: &Snapshot,
    all: BTreeMap<String, Vec<u8>>,
) -> (Snapshot, Vec<String>) {
    let (with_trial, errors) = Snapshot::from_files(all);
    let (_, before) = Snapshot::from_files(main.files.clone());
    let refused = errors
        .into_iter()
        .filter(|e| {
            !before
                .iter()
                .any(|b| b.path == e.path && b.message == e.message)
        })
        .map(|e| e.to_string())
        .chain(
            tenir_charter::placements(main, &with_trial)
                .into_iter()
                .map(|e| e.message),
        )
        .collect();
    (with_trial, refused)
}

/// The branch of the change that places a trial's entry.
fn try_branch(prefix: &str, w: &WorkloadRef, hash: &str) -> String {
    format!("{prefix}trial/{}/{}-{hash}", w.team, w.name)
}

/// The branch of the change that takes a trial's entry off.
fn end_branch(prefix: &str, w: &WorkloadRef, hash: &str) -> String {
    format!("{prefix}trial-end/{}/{}-{hash}", w.team, w.name)
}

/// The most comments Tenir makes on one head about a trial that waits.
const WAIT_COMMENTS_MAX: usize = 3;

impl<H, S, G, C> Keeper<H, S, G, C>
where
    H: GitHost + Sync,
    S: RecordSource + Sync,
    G: tenir_cluster::gitops::GitOpsEngine + Sync,
    C: Checker + Sync,
{
    /// Moves a declared agent's trial one step.
    pub(crate) async fn agent_trial_step(&self, ask: Ask<'_>) -> Result<Step, Error> {
        let Ask {
            main,
            dir,
            workload,
            status,
            comments,
            charter,
            declaration,
            found,
            agent,
            trials,
        } = ask;
        let number = status.change.number;
        let platform = main.platforms.get(&self.cluster);
        // A placed agent of this name: its new version's trial waits for
        // versions.
        if platform.is_some_and(|p| {
            p.agents
                .iter()
                .any(|a| &a.workload == workload && a.trial.is_none())
        }) {
            return Ok(Step::Card(None));
        }
        let declared = agent.completed.allocation.as_ref();
        let size_of = |ran: &Size| Size {
            cpu: declared.map_or_else(|| ran.cpu.clone(), |a| a.cpu.clone()),
            memory: declared.map_or_else(|| ran.memory.clone(), |a| a.memory.clone()),
        };
        let tried =
            match agent_trial::entry(workload, &agent.completed, &dir.workload, number, charter) {
                Ok(tried) => tried,
                Err(why) => {
                    let zero = || tenir_record::values::Quantity::parse("0").expect("a quantity");
                    let ran = Size {
                        cpu: zero(),
                        memory: zero(),
                    };
                    return Ok(Step::Card(Some(Box::new(Trialled {
                        declared: size_of(&ran),
                        ran,
                        outcome: Outcome::NotTried(why),
                        outside: Vec::new(),
                        run: None,
                    }))));
                }
            };
        let entry = &tried.entry;
        let ran = Size {
            cpu: entry.allocation.cpu.clone(),
            memory: entry.allocation.memory.clone(),
        };
        let declared = size_of(&ran);
        let hash = entry_hash(entry);
        let carry = run_key(entry, &dir.workload.image.to_string());
        let Some(run) = trials.agent_trial(declaration, &hash).await else {
            return Ok(Step::Card(None));
        };
        let Some(ready) = entry.serve.ready.clone() else {
            return Ok(Step::Held(
                "The draft names no ready path, and Tenir runs the image once only with one, the path that answers 200 once the agent can take requests: write serve.ready in the declaration.".into(),
            ));
        };
        // A card carries, in its mark, the run of a pass with a start
        // measured on a clean line, and nothing else: a card with no mark
        // leaves the next card of the declaration to run the trial again.
        let card = |outcome: Outcome, run: Option<draft::TrialRun>| {
            Ok(Step::Card(Some(Box::new(Trialled {
                outcome,
                ran: ran.clone(),
                declared: declared.clone(),
                outside: tried.outside.clone(),
                run,
            }))))
        };
        let exposed = found
            .inspection
            .as_ref()
            .map(|i| i.exposed_ports.clone())
            .unwrap_or_default();
        // A pass with a start measured on a clean line, for an earlier card
        // of the same run's key (the image, its ready path and what the trial
        // runs with), is not run again: what its Job saw is judged again
        // against the declaration as it stands, which changes only what the
        // card says of the start. Nothing else is carried: a refusal, a pass
        // with no measured start and a trial that told nothing leave the next
        // card to run the trial again.
        if let Some((seen, at)) = comments
            .iter()
            .rev()
            .filter(|c| charter.bot.matches(&c.author) && agent_trial::has_run_mark(&c.body))
            .find_map(|c| agent_trial::earlier_run(&c.body, &carry))
            && let Verdict::Answered(Start::Measured(start_ms)) =
                agent_trial::judge(&seen, ready.as_str(), &ran, &declared, &exposed)
        {
            let run = draft::TrialRun {
                hash: carry,
                at,
                carried: true,
                seen,
            };
            return card(Outcome::Passed(Start::Measured(start_ms)), Some(run));
        }
        let placed = platform.and_then(|p| {
            p.agents
                .iter()
                .find(|a| &a.workload == workload && a.trial.is_some())
        });
        // Another open declaration of the same agent is being tried: this
        // one waits for that trial to end, and replaces nothing of it.
        let other = placed
            .and_then(|p| p.trial)
            .filter(|n| *n != number)
            .or_else(|| {
                self.trying.lock().ok().and_then(|t| {
                    t.wants
                        .get(workload)
                        .map(|(n, _)| *n)
                        .filter(|n| *n != number)
                })
            });
        if let Some(other) = other {
            self.say_trial(
                status,
                comments,
                charter,
                &format!("#{other} declares `{workload}` too, and its trial runs first: this one is tried once that trial is done."),
            )
            .await?;
            return Ok(Step::Waits);
        }
        let key = (number, hash.clone());
        let mark_tried = || {
            if let Ok(mut trying) = self.trying.lock() {
                trying.tried.insert((workload.clone(), hash.clone()));
            }
        };
        let overdue = || {
            self.trying.lock().ok().is_some_and(|t| {
                t.placed_seen
                    .get(&key)
                    .is_some_and(|at| at.elapsed() >= self.trial_read_within)
            })
        };
        let overdue_words = format!(
            "Tenir could not read its result within {} minutes of placing its draft version, and ended it",
            self.trial_read_within.as_secs() / 60
        );
        match run {
            // Its Job's pod started no container: the image has not run, and
            // past the bound the trial says so.
            AgentRun::Pending => {
                if overdue() {
                    trials.clean_agent_trial(declaration).await;
                    return card(
                        Outcome::NotTried(format!(
                            "the trial's Job did not start its container within {} minutes of placing its draft version, and Tenir ended it",
                            self.trial_read_within.as_secs() / 60
                        )),
                        None,
                    );
                }
                mark_tried();
                Ok(Step::Waits)
            }
            AgentRun::Running => {
                if overdue() {
                    trials.clean_agent_trial(declaration).await;
                    return card(Outcome::TellsNothing(overdue_words), None);
                }
                mark_tried();
                Ok(Step::Waits)
            }
            AgentRun::Ended(result) => {
                trials.clean_agent_trial(declaration).await;
                let seen = match result {
                    Ok(seen) => seen,
                    Err(why) => return card(Outcome::TellsNothing(why), None),
                };
                if let Ok(mut trying) = self.trying.lock() {
                    trying.keep_read(number, seen.clone());
                }
                let verdict = agent_trial::judge(&seen, ready.as_str(), &ran, &declared, &exposed);
                // The run of a pass with a measured start, for its card's
                // mark.
                let run = || draft::TrialRun {
                    hash: carry.clone(),
                    at: jiff::Timestamp::now()
                        .strftime("%Y-%m-%dT%H:%M:%SZ")
                        .to_string(),
                    carried: false,
                    seen: seen.clone(),
                };
                eprintln!(
                    "tenir keeper: #{number}, {workload}: the trial saw {} answers and ended its session with {:?}: {verdict:?}",
                    seen.answers.len(),
                    seen.ended
                );
                match verdict {
                    // A start measured on a clean line is carried; the rest
                    // is not, and the next card runs the trial again.
                    Verdict::Answered(Start::Measured(start_ms)) => {
                        card(Outcome::Passed(Start::Measured(start_ms)), Some(run()))
                    }
                    Verdict::Answered(start) => card(Outcome::Passed(start), None),
                    Verdict::TellsNothing { why, tried: true } => {
                        card(Outcome::TellsNothing(why), None)
                    }
                    Verdict::TellsNothing { why, tried: false } => {
                        card(Outcome::NotReached(why), None)
                    }
                    Verdict::Refused(why) => {
                        self.refuse_trial(status, workload, comments, charter, &why)
                            .await?;
                        Ok(Step::Refused)
                    }
                }
            }
            AgentRun::NotStarted if placed == Some(entry) => {
                if let Ok(mut trying) = self.trying.lock() {
                    trying
                        .placed_seen
                        .entry(key.clone())
                        .or_insert_with(Instant::now);
                }
                // Its Job never started: the image did not run.
                if overdue() {
                    return card(
                        Outcome::NotTried(format!(
                            "its draft version was placed, and the door did not serve it, or the trial's Job did not start, within {} minutes, so Tenir took it off",
                            self.trial_read_within.as_secs() / 60
                        )),
                        None,
                    );
                }
                mark_tried();
                if !self.seen_served(main, workload) {
                    self.say_trial(
                        status,
                        comments,
                        charter,
                        "Its draft version is placed, and the trial waits until the door serves it and the team's session driver has read its file.",
                    )
                    .await?;
                    return Ok(Step::Waits);
                }
                // The keeper starts the Job only while the guard on its
                // right is there.
                if let Err(why) = trials.agent_trial_guard(&workload.team).await {
                    return card(Outcome::NotTried(why), None);
                }
                let version =
                    tenir_packs::render::version_name(&entry.image).map_err(Error::Change)?;
                let image = platform
                    .map(|p| tenir_packs::render::door::tenir_image(p, &self.packs))
                    .unwrap_or_default();
                let job = agent_trial::job(&agent_trial::TrialJob {
                    workload,
                    number,
                    tenir_image: &image,
                    version: &version,
                    ready: ready.as_str(),
                    per_tenant: false,
                });
                match trials.start_agent_trial(&job, &hash).await {
                    Ok(()) => {
                        eprintln!(
                            "tenir keeper: #{number}, {workload}: the trial's Job runs the draft version {version} once, through the door's candidate route"
                        );
                        Ok(Step::Waits)
                    }
                    // The cluster refused the Job: the image did not run.
                    Err(e) => card(
                        Outcome::NotTried(format!(
                            "the cluster refused the trial's Job in {}: {}",
                            tenir_record::agent::runs_namespace(&workload.team),
                            crate::draft::shown_within(&e, 300)
                        )),
                        None,
                    ),
                }
            }
            AgentRun::NotStarted => {
                if let Some(why) = self
                    .trial_missing(main, platform, workload, entry, charter, trials)
                    .await
                {
                    return card(Outcome::NotTried(why), None);
                }
                let branch = try_branch(&self.branch_prefix, workload, &hash);
                let state = self.closed.branch(&self.host, &branch).await?;
                if let Branch::Closed(closed) = &state {
                    return card(
                        Outcome::NotTried(format!(
                            "a person closed #{}, the change that placed its draft version for the trial",
                            closed.change.number
                        )),
                        None,
                    );
                }
                // A draft version whose change does not merge in time is
                // not tried: the change is closed. The time counts from when
                // the keeper first sees the change open.
                let waited = matches!(state, Branch::Open(_))
                    && self.trying.lock().ok().is_some_and(|mut t| {
                        t.wanted_since
                            .entry(key.clone())
                            .or_insert_with(Instant::now)
                            .elapsed()
                            >= self.trial_read_within
                    });
                if waited {
                    let minutes = self.trial_read_within.as_secs() / 60;
                    let why = match &state {
                        Branch::Open(found) => {
                            self.host
                                .comment(
                                    &found.change,
                                    &format!(
                                        "{}: it did not merge within {minutes} minutes, and the trial of `{workload}` is said on #{number} as not tried.",
                                        crate::branch::CLOSED_BY_TENIR
                                    ),
                                )
                                .await?;
                            self.host.close_change(&found.change).await?;
                            format!(
                                "#{}, the change that places its draft version for the trial, did not merge within {minutes} minutes, and Tenir closed it",
                                found.change.number
                            )
                        }
                        _ => format!("its draft version was not placed within {minutes} minutes"),
                    };
                    return card(Outcome::NotTried(why), None);
                }
                if let Ok(mut trying) = self.trying.lock() {
                    trying
                        .wants
                        .insert(workload.clone(), (number, entry.clone()));
                }
                self.say_trial(
                    status,
                    comments,
                    charter,
                    &format!(
                        "Tenir runs the image once before it proposes it, as one session of a draft version that serves nobody, at the draft allocation of {} CPU and {}. It places the draft version in a change of its own, and takes it off again once it has read the result.",
                        ran.cpu, ran.memory
                    ),
                )
                .await?;
                Ok(Step::Waits)
            }
        }
    }

    /// Which of a trial's conditions do not hold, in plain words: the trial
    /// needs nothing a person must approve, or it does not run.
    async fn trial_missing(
        &self,
        main: &Snapshot,
        platform: Option<&Platform>,
        workload: &WorkloadRef,
        entry: &PlacedAgent,
        charter: &Charter,
        trials: &dyn Trials,
    ) -> Option<String> {
        let team = &workload.team;
        let Some(platform) = platform else {
            return Some(agent_trial::not_tried::NO_PLATFORM.into());
        };
        if !charter
            .may_run
            .iter()
            .any(|m| m.kind == WorkloadType::Agent)
        {
            return Some(agent_trial::not_tried::NO_AGENTS.into());
        }
        let mut missing = Vec::new();
        let plan = crate::plan::plan(main, &self.cluster, &self.packs, &self.inputs_now());
        let pending = materialise::pending(main, &self.cluster, &plan);
        if let Some(why) = materialise::platform_waits(platform, &pending) {
            missing.push(format!(
                "{}: {}",
                agent_trial::not_tried::PLATFORM_NOT_BUILT,
                why.trim_start_matches("it ")
            ));
        }
        let has_objects = platform
            .agents
            .iter()
            .any(|a| &a.workload.team == team && a.trial.is_none())
            && materialise::agent_waits(platform, &pending, team).is_none();
        if !has_objects {
            missing.push(agent_trial::not_tried::team_has_no_agent(team));
        }
        if missing.is_empty() {
            // An earlier head's draft version of the same agent comes off
            // before this one is placed ([`Keeper::trial_changes`]): the
            // record checked is the one this entry will be placed in.
            let mut next = platform.clone();
            next.agents
                .retain(|a| !(a.workload == entry.workload && a.trial.is_some()));
            next.agents.push(entry.clone());
            next.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
            match execute::platform_files(main, &self.cluster, &self.packs, &next) {
                Ok(files) => {
                    let mut all = main.files.clone();
                    for (path, bytes) in files {
                        match bytes {
                            Some(bytes) => {
                                all.insert(path, bytes);
                            }
                            None => {
                                all.remove(&path);
                            }
                        }
                    }
                    let (with_trial, refused) = gate_refuses(main, all);
                    if !refused.is_empty() {
                        missing.push(format!(
                            "{}: {}",
                            agent_trial::not_tried::GATE_REFUSES,
                            refused.join("; ")
                        ));
                    }
                    let needs =
                        draft::dry_run(main, &with_trial, charter.bot.as_str(), &self.packs);
                    if !needs.is_empty() {
                        missing.push(format!(
                            "{}: {}",
                            agent_trial::not_tried::NOT_ALONE,
                            needs.join("; ")
                        ));
                    }
                }
                Err(why) => missing.push(format!("its draft version cannot be rendered: {why}")),
            }
        }
        if missing.is_empty()
            && let Err(why) = trials.agent_trial_guard(team).await
        {
            missing.push(why);
        }
        (!missing.is_empty()).then(|| missing.join("; "))
    }

    /// Says on the declaration what its trial waits for: once for each head
    /// and reason, at most [`WAIT_COMMENTS_MAX`] times for a head.
    async fn say_trial(
        &self,
        status: &ChangeStatus,
        comments: &[Comment],
        charter: &Charter,
        why: &str,
    ) -> Result<(), Error> {
        let mark = trial_mark(&status.head, "trial", why);
        if declare::marked(comments, charter, &mark) {
            return Ok(());
        }
        let on_head = format!("<!-- tenir:declaration trial {} ", status.head.0);
        let said = comments
            .iter()
            .filter(|c| charter.bot.matches(&c.author) && c.body.contains(&on_head))
            .count();
        self.say_once(format!(
            "#{}: the trial waits: {}",
            status.change.number,
            draft::hold_line(why)
        ));
        if said >= WAIT_COMMENTS_MAX {
            return Ok(());
        }
        self.host
            .comment(
                &status.change,
                &format!(
                    "The trial waits. {}\n\nNothing is drafted until it has run.\n\n{mark}",
                    draft::held_reason(why)
                ),
            )
            .await?;
        Ok(())
    }

    /// Says once on the head why the trial refused the image. Its entry
    /// comes off, as every read trial's does.
    async fn refuse_trial(
        &self,
        status: &ChangeStatus,
        workload: &WorkloadRef,
        comments: &[Comment],
        charter: &Charter,
        why: &str,
    ) -> Result<(), Error> {
        self.say_once(format!(
            "#{}, {workload}: not proposed: {}",
            status.change.number,
            draft::hold_line(why)
        ));
        let mark = trial_mark(&status.head, "refused", "");
        if declare::marked(comments, charter, &mark) {
            return Ok(());
        }
        let why = draft::held_reason(&tenir_secrets::filter(why).text);
        // No mark of the trial's run: a refusal is never carried, and the
        // next head of this pull request runs the trial again.
        self.host
            .comment(
                &status.change,
                &format!("{}\n\n{mark}", agent_trial::refusal_text(workload, &why)),
            )
            .await?;
        Ok(())
    }

    /// Whether the door was seen to serve the agent's file as the record
    /// renders it now.
    pub(crate) fn seen_served(&self, record: &Snapshot, agent: &WorkloadRef) -> bool {
        self.served_file(record, agent)
    }

    /// The change that places or takes off a trial's entry, when one is due:
    /// an entry that no open declaration is trying any more comes off, its
    /// result read, its time up, or its declaration closed or accepted; a
    /// declared agent's draft that is wanted is placed. One change at a time.
    pub(crate) async fn trial_changes(
        &self,
        record: &Snapshot,
        platform: &Platform,
    ) -> Result<Option<Status>, Error> {
        // A draft version taken off is forgotten as served: placed again,
        // it waits for the door and the driver again.
        self.forget_unplaced(platform);
        let (wants, kept, open) = match self.trying.lock() {
            Ok(mut t) => {
                t.end_closed.clear();
                (t.wants.clone(), t.kept.clone(), t.kept_open.clone())
            }
            Err(_) => return Ok(None),
        };
        let cluster = &self.cluster;
        let accepted = |w: &WorkloadRef| {
            record
                .workloads
                .get(w)
                .is_some_and(materialise::accepts_agent)
        };
        // Nothing is taken off before a tick has drafted every declaration:
        // until then, what a trial waits on is not known.
        if let Some(kept) = &kept {
            for entry in &platform.agents {
                let Some(number) = entry.trial else { continue };
                let w = &entry.workload;
                let hash = entry_hash(entry);
                if kept.contains(&(w.clone(), hash.clone())) && !accepted(w) {
                    continue;
                }
                // A declaration that is closed or accepted ends its trial
                // at once: its Job too, not left to its time to live.
                if (accepted(w) || !open.contains(&number))
                    && let Some(trials) = &self.trials
                {
                    trials.end_agent_trial(&w.team, number).await;
                }
                // A person who closed the change that takes it off holds it
                // there while the declaration's trial is all it serves.
                // Once the declaration is closed or accepted, or a later
                // head of it waits for a trial behind this entry, Tenir
                // opens the change again, under another name, once.
                let reopen = accepted(w)
                    || !open.contains(&number)
                    || wants
                        .get(w)
                        .is_some_and(|(n, e)| *n == number && e != entry);
                let mut branch = end_branch(&self.branch_prefix, w, &hash);
                if let Branch::Closed(closed) = self.closed.branch(&self.host, &branch).await? {
                    if !reopen {
                        self.end_closed(w, closed.change.number);
                        self.say_end_closed(number, w, &closed, true).await?;
                        continue;
                    }
                    branch = format!("{branch}-again");
                }
                match self.closed.branch(&self.host, &branch).await? {
                    Branch::Open(_) => continue,
                    Branch::Closed(closed) => {
                        self.end_closed(w, closed.change.number);
                        self.say_end_closed(number, w, &closed, false).await?;
                        continue;
                    }
                    Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
                }
                let mut next = platform.clone();
                next.agents.retain(|a| a != entry);
                let files = execute::platform_files(record, cluster, &self.packs, &next)
                    .map_err(Error::Change)?;
                let why = if accepted(w) {
                    "the agent is accepted, and is placed as it was accepted".to_owned()
                } else if !open.contains(&number) {
                    format!("its declaration, #{number}, is no longer open")
                } else {
                    format!("its trial is done: #{number} says what it found")
                };
                let title = format!("End the trial of {w} on {cluster}");
                let change = crate::branch::open(
                    &self.host,
                    NewChange {
                        branch,
                        title: title.clone(),
                        body: format!(
                            "Tenir takes off the draft version of `{w}` that its trial ran, since {why}. Its file under `apps/` and the door's route go with it; the team's session driver deletes its template, which no session is left on. Nothing of the trial stays for ops to approve away."
                        ),
                        files,
                    },
                )
                .await?;
                return Ok(Some(Status::Opened {
                    change: change.number,
                    title,
                }));
            }
        }
        let charter = record.charters.get(cluster);
        let agents_allowed =
            charter.is_some_and(|c| c.may_run.iter().any(|m| m.kind == WorkloadType::Agent));
        if !agents_allowed {
            return Ok(None);
        }
        for (w, (number, entry)) in &wants {
            if platform.agents.iter().any(|a| &a.workload == w) || accepted(w) {
                continue;
            }
            let branch = try_branch(&self.branch_prefix, w, &entry_hash(entry));
            match self.closed.branch(&self.host, &branch).await? {
                Branch::Open(_) | Branch::Closed(_) => continue,
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
            let mut next = platform.clone();
            next.agents.push(entry.clone());
            next.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
            let files = match execute::platform_files(record, cluster, &self.packs, &next) {
                Ok(files) => files,
                Err(why) => {
                    self.say_once(format!(
                        "#{number}, {w}: the draft version for its trial cannot be rendered: {why}"
                    ));
                    continue;
                }
            };
            let title = format!("Try {w} on {cluster}");
            let change = crate::branch::open(
                &self.host,
                NewChange {
                    branch,
                    title: title.clone(),
                    body: format!(
                        "Tenir places a draft version of `{w}`, declared in #{number}, to run its image `{}` once before it proposes it. No person approved it, so it runs small and closed: one session at most, at the charter's draft allocation of {} CPU and {} whatever the declaration asks, no model credential, only the declared hosts the charter already lets {} reach, and no repository or other agent. It serves nobody: its one caller is {}'s trial account, which the session driver admits on this draft version's candidate route alone and on no other agent's, and the trial's Job runs as that account. Its file under `apps/` and the door's routes come with it. Tenir takes it off again as soon as it has read the trial's result, or after {} minutes without one, or when the declaration closes.",
                        entry.image,
                        entry.allocation.cpu,
                        entry.allocation.memory,
                        w.team,
                        w.team,
                        self.trial_read_within.as_secs() / 60
                    ),
                    files,
                },
            )
            .await?;
            return Ok(Some(Status::Opened {
                change: change.number,
                title,
            }));
        }
        Ok(None)
    }

    /// Notes that a person closed `closed`, the change that takes off the
    /// draft version of `w`'s trial, for the words of what waits on it.
    fn end_closed(&self, w: &WorkloadRef, closed: u64) {
        if let Ok(mut trying) = self.trying.lock() {
            trying.end_closed.insert(w.clone(), closed);
        }
    }

    /// What an accepted agent's hold says while the draft version its
    /// trial ran stays because a person closed the change that takes it
    /// off, if one did.
    pub(crate) fn end_closed_words(&self, w: &WorkloadRef) -> Option<String> {
        let closed = self.trying.lock().ok()?.end_closed.get(w).copied()?;
        Some(format!(
            "{}: a person closed #{closed}, the change that takes it off; reopen #{closed}, or take the draft version off by hand",
            materialise::TRIAL_WAITS
        ))
    }

    /// Says once on the declaration that a person closed the change that
    /// takes its trial's draft version off: it stays on the platform until
    /// a person takes it off or reopens that change, or, while `again` says
    /// so, until Tenir opens it again. Only Tenir's own comment says it was
    /// said: Tenir opened `closed`.
    async fn say_end_closed(
        &self,
        number: u64,
        w: &WorkloadRef,
        closed: &ChangeStatus,
        again: bool,
    ) -> Result<(), Error> {
        let (tenir, closed) = (&closed.author, closed.change.number);
        let declaration = ChangeRef {
            number,
            branch: String::new(),
        };
        let mark = format!("<!-- tenir:declaration trial-end-closed {closed} -->");
        let comments = self.host.comments(&declaration).await?;
        if comments
            .iter()
            .any(|c| c.author == *tenir && c.body.contains(&mark))
        {
            return Ok(());
        }
        self.say_once(format!(
            "#{number}, {w}: #{closed}, which takes its trial's draft version off, was closed by a person"
        ));
        self.host
            .comment(
                &declaration,
                &if again {
                    format!(
                        "A person closed #{closed}, the change that takes off the draft version of `{w}` that its trial ran. It stays on the platform, serving nobody, until #{closed} is reopened and merged; Tenir opens the change again, under another name, once this declaration is closed or accepted, or a later push to it waits for a trial.\n\n{mark}"
                    )
                } else {
                    format!(
                        "A person closed #{closed}, the change that takes off the draft version of `{w}` that its trial ran, which Tenir had opened again. It stays on the platform, serving nobody, until #{closed} is reopened and merged or a person takes it off: Tenir opens no other change for it.\n\n{mark}"
                    )
                },
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tenir_record::Snapshot;
    use tenir_record::platform::{Placed, PlacedAgent};

    use super::gate_refuses;

    const IMAGE: &str = "ghcr.io/acme/agents/untried@sha256:6161616161616161616161616161616161616161616161616161616161616161";

    /// Main of `agents-placed`, with `edit` made to its platform file.
    fn main_with(edit: &dyn Fn(&mut tenir_record::platform::Platform)) -> Snapshot {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/records/trees/agents-placed");
        let (mut main, errors) = Snapshot::from_dir(&root).unwrap();
        assert!(errors.is_empty(), "{errors:#?}");
        let lab = tenir_record::Name::new("lab").unwrap();
        let mut platform = main.platforms[&lab].clone();
        edit(&mut platform);
        main.files.insert(
            "platform/lab/platform.yaml".into(),
            serde_saphyr::to_string(&platform).unwrap().into_bytes(),
        );
        Snapshot::from_files(main.files).0
    }

    /// A trial's entry for growth/untried, as the keeper makes one.
    fn trial() -> PlacedAgent {
        serde_saphyr::from_str(&format!(
            "workload: growth/untried\nimage: {IMAGE}\nserve:\n  ready: /healthz\n  resumeWithin: 8s\n  sessions: {{ max: 1 }}\nreach:\n  hosts: [api.github.com]\nallocation: {{ cpu: \"1\", memory: 2Gi, atOnce: 1 }}\ntrial: 7\n"
        ))
        .unwrap()
    }

    /// A task still placed under the declared agent's name, its file gone:
    /// the record with the trial's entry does not read, so the gate fails
    /// the change, and the keeper counts that as a refusal. A clean entry
    /// over the same main is refused for nothing.
    #[test]
    fn the_record_s_errors_with_the_trial_count_as_the_gate_s_refusal() {
        let task: Placed = serde_saphyr::from_str(&format!(
            "workload: growth/untried\nimage: {IMAGE}\noriginal: {IMAGE}\ncommand: [python3]\nfinishWithin: 5m\nallocation: {{ cpu: 500m, memory: 1Gi, atOnce: 1 }}\n"
        ))
        .unwrap();
        let main = main_with(&|p| p.workloads.push(task.clone()));
        let with = |main: &Snapshot| {
            let mut all = main.files.clone();
            let lab = tenir_record::Name::new("lab").unwrap();
            let mut platform = main.platforms[&lab].clone();
            platform.agents.push(trial());
            platform.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
            all.insert(
                "platform/lab/platform.yaml".into(),
                serde_saphyr::to_string(&platform).unwrap().into_bytes(),
            );
            all
        };
        let (_, refused) = gate_refuses(&main, with(&main));
        assert!(
            refused
                .iter()
                .any(|r| r.contains("growth/untried is placed more than once")),
            "{refused:#?}"
        );
        let clean = main_with(&|_| {});
        let (_, refused) = gate_refuses(&clean, with(&clean));
        assert_eq!(refused, Vec::<String>::new());
    }

    /// Errors that main already has are not the trial's: a main where a
    /// task is placed twice under another name gives a clean entry no
    /// refusal, though the record with it still holds that error.
    #[test]
    fn main_s_own_errors_are_not_the_trial_s() {
        let twice: Placed = serde_saphyr::from_str(&format!(
            "workload: growth/twice\nimage: {IMAGE}\noriginal: {IMAGE}\ncommand: [python3]\nfinishWithin: 5m\nallocation: {{ cpu: 500m, memory: 1Gi, atOnce: 1 }}\n"
        ))
        .unwrap();
        let main = main_with(&|p| {
            p.workloads.push(twice.clone());
            p.workloads.push(twice.clone());
        });
        let (_, errors) = Snapshot::from_files(main.files.clone());
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("growth/twice appears more than once")),
            "{errors:#?}"
        );
        // The platform file with the trial's entry added: main's own does
        // not read, so it is made from the clean one.
        let mut all = main.files.clone();
        let lab = tenir_record::Name::new("lab").unwrap();
        let mut platform = main_with(&|_| {}).platforms[&lab].clone();
        platform.workloads.push(twice.clone());
        platform.workloads.push(twice.clone());
        platform.agents.push(trial());
        platform.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
        all.insert(
            "platform/lab/platform.yaml".into(),
            serde_saphyr::to_string(&platform).unwrap().into_bytes(),
        );
        let (with_trial, refused) = gate_refuses(&main, all);
        assert_eq!(refused, Vec::<String>::new());
        assert!(
            Snapshot::from_files(with_trial.files)
                .1
                .iter()
                .any(|e| e.message.contains("growth/twice appears more than once"))
        );
    }
}
