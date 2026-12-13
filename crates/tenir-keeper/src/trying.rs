// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! How the keeper moves a declared agent's trial on (design 4, steps 3 and
//! 4; [`crate::agent_trial`] has what it measures and its rules).
//!
//! For a team's first agent nothing of what the trial runs on is there yet,
//! and each part comes with its own approval, as it would for the agent's
//! placement, only earlier:
//!
//! 1. The owner declares the agent. Tenir stages its image and inspects it,
//!    alone.
//! 2. The declaration gives the planner the team
//!    ([`crate::plan::Inputs::agent_trials`]), so the plan wants Agent
//!    Substrate with the team's atespace, the worker pool and the door. Ops
//!    approve their install and settings, as the charter has them approve
//!    any first install. The declaration says once what the trial waits
//!    for.
//! 3. Once the platform can serve the team's agents, Tenir places the trial's
//!    entry, the draft version, in a change of its own. For a team's first
//!    agent it is a change of the class `team`, since it brings the team's
//!    session driver and scenario account: ops approve it as they would the
//!    placement. For a team that has an agent it is Tenir's, like the
//!    placement of what was accepted.
//! 4. Once the door serves the draft version and the team's driver has read
//!    its file, the keeper starts the trial's Job, reads its line once it
//!    ends, and deletes it.
//! 5. A draft that holds is posted on the card with what was measured, and
//!    the owner accepts it or not, as before. The accepted agent is placed
//!    over the trial's entry. An image the trial refuses is not proposed: the
//!    owner reads why, and Tenir takes the entry off in a change of its own.
//!    A trial that tells nothing of the image holds the draft, and is run
//!    again.
//!
//! A trial's entry goes when its declaration does: it is taken off once the
//! declaration's pull request is no longer open and the record does not
//! accept the agent.

use std::collections::{BTreeMap, BTreeSet};

use tenir_githost::{ChangeStatus, Comment, GitHost, NewChange, Revision};
use tenir_record::charter::{Charter, WorkloadType};
use tenir_record::platform::{PlacedAgent, Platform};
use tenir_record::snapshot::WorkloadDir;
use tenir_record::values::WorkloadRef;
use tenir_record::{Name, Snapshot};

use crate::agent_trial::{self, Verdict};
use crate::branch::Branch;
use crate::declare::{self, Declaration};
use crate::draft::{self, AgentDraft, Found};
use crate::execute::Checker;
use crate::trial::{AgentRun, Trials};
use crate::{Error, Keeper, RecordSource, Status, execute, materialise};

/// What the declared agents' trials need, as this tick's drafting found.
#[derive(Debug, Default)]
pub(crate) struct Trying {
    /// The open declarations of agents, as the planner counts them, by
    /// declaration.
    pub declared: BTreeMap<u64, crate::plan::AgentTrial>,
    /// The open declarations of agents, by number.
    open: BTreeSet<u64>,
    /// The entries to place, by agent: the declaration and the entry.
    wants: BTreeMap<WorkloadRef, (u64, PlacedAgent)>,
    /// The entries whose trial refused the image, to take off.
    ended: BTreeSet<(WorkloadRef, String)>,
    /// The heads whose trial refused the image, by declaration.
    refused: BTreeMap<u64, Revision>,
}

impl Trying {
    pub fn start_tick(&mut self) {
        self.open.clear();
        self.wants.clear();
    }

    /// A pull request open on this tick, whatever it is.
    pub fn seen_open(&mut self, number: u64) {
        self.open.insert(number);
    }

    /// A declared agent, as its declaration's head holds it. It is kept
    /// while its pull request is open, its card posted or not.
    pub fn declared(
        &mut self,
        workload: &WorkloadRef,
        number: u64,
        declared: &tenir_record::workload::Workload,
    ) {
        self.declared.insert(
            number,
            crate::plan::AgentTrial {
                team: workload.team.to_string(),
                allocation: declared.allocation.clone(),
            },
        );
    }

    /// The end of the tick's drafting: a declaration no longer open is
    /// counted no longer.
    pub fn end_tick(&mut self) {
        let open = self.open.clone();
        self.declared.retain(|number, _| open.contains(number));
        self.refused.retain(|number, _| open.contains(number));
    }

    pub fn refused(&self, number: u64, head: &Revision) -> bool {
        self.refused.get(&number) == Some(head)
    }
}

/// What a declared agent's trial leads to on this tick.
pub(crate) enum Step {
    /// It goes on: nothing to post yet.
    Waits,
    /// The card, with the measured start when the image ran.
    Card(Option<u64>),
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

/// What the card of an agent drafted with no trial says of it, when the
/// agent is placed already: a new version's trial waits for versions.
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
            format!("Tenir runs no trial of `{workload}`: it is placed already, and a new version's trial waits for versions to be built.")
        })
}

/// The mark of a comment Tenir makes about a declared agent's trial: the
/// head, the kind and a hash of the words without their digits, so each
/// head is told each reason once.
fn trial_mark(head: &Revision, kind: &str, reason: &str) -> String {
    use sha2::{Digest, Sha256};
    let words: String = reason.chars().filter(|c| !c.is_ascii_digit()).collect();
    let hash: String = Sha256::digest(words.as_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("<!-- tenir:declaration {kind} {} {hash} -->", head.0)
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
        let entry = match agent_trial::entry(workload, &agent.completed, &dir.workload, number) {
            Ok(entry) => entry,
            Err(why) => {
                return Ok(Step::Held(format!(
                    "Tenir cannot make the draft version that its trial runs: {why}."
                )));
            }
        };
        let hash = entry_hash(&entry);
        let Some(run) = trials.agent_trial(declaration, &hash).await else {
            return Ok(Step::Card(None));
        };
        let Some(ready) = entry.serve.ready.clone() else {
            return Ok(Step::Held(
                "The draft names no ready path, and Tenir runs the image once only with one, the path that answers 200 once the agent can take requests: write serve.ready in the declaration.".into(),
            ));
        };
        let placed = platform.and_then(|p| {
            p.agents
                .iter()
                .find(|a| &a.workload == workload && a.trial.is_some())
        });
        match run {
            AgentRun::Running => Ok(Step::Waits),
            AgentRun::Ended(result) => {
                trials.clean_agent_trial(declaration).await;
                let seen = match result {
                    Ok(seen) => seen,
                    Err(why) => return Ok(Step::Held(why)),
                };
                let exposed = found
                    .inspection
                    .as_ref()
                    .map(|i| i.exposed_ports.clone())
                    .unwrap_or_default();
                let verdict =
                    agent_trial::judge(&seen, ready.as_str(), &entry.allocation.cpu, &exposed);
                eprintln!(
                    "tenir keeper: #{number}, {workload}: the trial saw {} answers and ended its session with {:?}: {verdict:?}",
                    seen.answers.len(),
                    seen.ended
                );
                match verdict {
                    Verdict::Holds { start_ms } => Ok(Step::Card(Some(start_ms))),
                    Verdict::Failed(why) => Ok(Step::Held(why)),
                    Verdict::Refused(why) => {
                        self.refuse_trial(status, workload, comments, charter, &entry, &hash, &why)
                            .await?;
                        Ok(Step::Refused)
                    }
                }
            }
            AgentRun::NotStarted => {
                if placed != Some(&entry) {
                    if let Ok(mut trying) = self.trying.lock() {
                        trying
                            .wants
                            .insert(workload.clone(), (number, entry.clone()));
                    }
                    let why = self.trial_waits(main, platform, &workload.team);
                    self.say_trial(status, comments, charter, &why).await?;
                    return Ok(Step::Waits);
                }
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
                });
                match trials.start_agent_trial(&job, &hash).await {
                    Ok(()) => {
                        eprintln!(
                            "tenir keeper: #{number}, {workload}: the trial's Job runs the draft version {version} once, through the door's candidate route"
                        );
                        Ok(Step::Waits)
                    }
                    Err(e) => Ok(Step::Held(format!(
                        "Tenir could not start the trial's Job in {}: {e}.",
                        tenir_record::agent::runs_namespace(&workload.team)
                    ))),
                }
            }
        }
    }

    /// What a trial whose entry is not placed waits for.
    fn trial_waits(&self, main: &Snapshot, platform: Option<&Platform>, team: &Name) -> String {
        let lead = "Tenir runs the image once, as one session of a draft version that serves nobody, before it proposes it.";
        let Some(platform) = platform else {
            return format!(
                "{lead} The cluster has no platform yet: Tenir proposes its build, with Agent Substrate, the worker pool and the door, which ops approve. The trial runs once it is built."
            );
        };
        let plan = crate::plan::plan(main, &self.cluster, &self.packs, &self.inputs_now());
        let pending = materialise::pending(main, &self.cluster, &plan);
        match materialise::agent_waits(platform, &pending, team) {
            Some(why) => format!(
                "{lead} The platform cannot serve {team}'s agents yet: {why}. Ops approve each change of the platform it needs, and the trial runs once they are made."
            ),
            None => format!(
                "{lead} Tenir places the draft version in a change of its own; for {team}'s first agent it brings the team's session driver, and ops approve it as they would the agent's placement."
            ),
        }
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

    /// Says once on the head why the trial refused the image, and has its
    /// entry taken off.
    #[allow(clippy::too_many_arguments)]
    async fn refuse_trial(
        &self,
        status: &ChangeStatus,
        workload: &WorkloadRef,
        comments: &[Comment],
        charter: &Charter,
        entry: &PlacedAgent,
        hash: &str,
        why: &str,
    ) -> Result<(), Error> {
        if let Ok(mut trying) = self.trying.lock() {
            trying
                .refused
                .insert(status.change.number, status.head.clone());
            trying.ended.insert((workload.clone(), hash.to_owned()));
        }
        let _ = entry;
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
        self.host
            .comment(
                &status.change,
                &format!(
                    "Tenir does not propose `{workload}` as it stands. It ran the image once, as one session of a draft version that serves nobody, and:\n\n{why}\n\n{}\n\n{mark}",
                    agent_trial::WHAT_NEXT
                ),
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
    /// an entry whose trial refused the image, or whose declaration is no
    /// longer open, comes off; a declared agent's draft that waits is placed
    /// once the platform can serve its team. One change at a time.
    pub(crate) async fn trial_changes(
        &self,
        record: &Snapshot,
        platform: &Platform,
    ) -> Result<Option<Status>, Error> {
        let (open, wants, ended) = match self.trying.lock() {
            Ok(t) => (t.open.clone(), t.wants.clone(), t.ended.clone()),
            Err(_) => return Ok(None),
        };
        let cluster = &self.cluster;
        let accepted = |w: &WorkloadRef| {
            record
                .workloads
                .get(w)
                .is_some_and(materialise::accepts_agent)
        };
        for entry in platform.agents.iter() {
            let Some(number) = entry.trial else { continue };
            let w = &entry.workload;
            if accepted(w) {
                continue;
            }
            let refused = ended.contains(&(w.clone(), entry_hash(entry)));
            if open.contains(&number) && !refused {
                continue;
            }
            let branch = format!(
                "{}trial-end/{}/{}-{}",
                self.branch_prefix,
                w.team,
                w.name,
                entry_hash(entry)
            );
            match self.closed.branch(&self.host, &branch).await? {
                Branch::Open(_) | Branch::Closed(_) => continue,
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
            let mut next = platform.clone();
            next.agents.retain(|a| a != entry);
            let files = execute::platform_files(record, cluster, &self.packs, &next)
                .map_err(Error::Change)?;
            let why = if refused {
                format!("its trial refused the image, as #{number} says")
            } else {
                format!("its declaration, #{number}, is no longer open")
            };
            let title = format!("End the trial of {w} on {cluster}");
            let change = crate::branch::open(
                &self.host,
                NewChange {
                    branch,
                    title: title.clone(),
                    body: format!(
                        "Tenir takes off the draft version of `{w}` that its trial ran, since {why}. Its file under `apps/` and the door's route go with it; the team's session driver deletes its template, which no session is left on. Nothing of it stays."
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
        let charter = record.charters.get(cluster);
        let agents_allowed =
            charter.is_some_and(|c| c.may_run.iter().any(|m| m.kind == WorkloadType::Agent));
        if !agents_allowed {
            return Ok(None);
        }
        let plan = crate::plan::plan(record, cluster, &self.packs, &self.inputs_now());
        let pending = materialise::pending(record, cluster, &plan);
        for (w, (number, entry)) in &wants {
            if platform.agents.contains(entry)
                || platform
                    .agents
                    .iter()
                    .any(|a| &a.workload == w && a.trial.is_none())
                || accepted(w)
            {
                continue;
            }
            if materialise::agent_waits(platform, &pending, &w.team).is_some() {
                continue;
            }
            let branch = format!(
                "{}trial/{}/{}-{}",
                self.branch_prefix,
                w.team,
                w.name,
                entry_hash(entry)
            );
            match self.closed.branch(&self.host, &branch).await? {
                Branch::Open(_) | Branch::Closed(_) => continue,
                Branch::Free | Branch::Orphan | Branch::Merged(_) => {}
            }
            let mut next = platform.clone();
            match next.agents.iter_mut().find(|a| &a.workload == w) {
                Some(was) => *was = entry.clone(),
                None => {
                    next.agents.push(entry.clone());
                    next.agents.sort_by(|a, b| a.workload.cmp(&b.workload));
                }
            }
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
                        "Tenir places a draft version of `{w}`, declared in #{number}, to run its image `{}` once before it proposes it (design 4, step 3). The draft version serves nobody: its one caller is {}'s scenario account, which reaches it on the door's candidate route alone, and the trial's Job runs as that account. It runs one session at most, under the workload's own limits of {} CPU and {}, with the hosts the declaration names and no model. Its file under `apps/`, the door's routes and, for a team's first agent, the team's session driver and scenario account under `system/` come with it. Tenir takes it off when the trial refuses the image or the declaration closes, and places the accepted agent over it.",
                        entry.image, w.team, entry.allocation.cpu, entry.allocation.memory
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
}
