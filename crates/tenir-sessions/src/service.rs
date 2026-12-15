// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One pass of a team's session driver over its agents: while this replica
//! holds the lease, read the agents' ConfigMaps, make sure Substrate holds
//! the templates their files give, and bring every session's egress policy
//! to its agent's rules, so that a changed reach, a narrowed
//! one included, holds for every session, running or suspended, within one
//! pass. The `tenir session-driver` mode runs it every half minute, beside the
//! loop that renews the lease.
//!
//! The cost of a pass, for `V` versions and `N` sessions in all: one
//! `GetActorTemplate` for each version (and a create for each one Substrate
//! lacks), one `ListActors` and one `ListActorTemplates` for the team (one
//! call for each page), and one `GetActorEgressPolicy` for each session.
//! Only a session whose policy differs costs two calls more (a read and an
//! `UpdateActorEgressPolicy`), and one whose policy is missing one more
//! (`CreateActorEgressPolicy`). So `V + N + 2` calls when nothing changed.
//!
//! Then what the agent's file says about its versions
//! ([`Driver::versions_pass`]), for an agent whose file this pass took: a
//! template its file no longer names and no session is on is deleted, and a
//! retiring agent's sessions are ended, then its templates deleted, each a
//! bounded number a pass. A template that looks like an agent's and whose
//! agent no ConfigMap names any more (a trial's draft version, or an agent
//! whose file was taken away) is deleted once two passes in a row of the
//! term find no actor on it ([`Driver::delete_left_template`]), but only
//! when this replica saw that template in the agent's file before the agent
//! dropped out of the files: the team's atespace also holds what is not an
//! agent's, such as AX's task templates. One a session is on stays. What
//! the driver did not see (an agent's template left while both replicas
//! restarted, or a task's template) stays until someone deletes it by hand:
//! each pass's log names them, in a line that begins "template(s) whose
//! names look like an agent's", when the list changes.
//! Sessions that were suspended when a version was marked "move everyone"
//! are the door's server's to move ([`crate::door`]), a few a second, as it
//! suspends. The sessions' reads run with at
//! most [`crate::driver::REACH_IN_FLIGHT`] in flight: at 5,000 sessions and
//! 10 ms a call, a pass takes about 3 s, where one read after another took
//! about 50 s, past the half minute between passes.
//!
//! A pass changes nothing that is already as the files say, so it can run
//! as often as it likes and after any handover.
//!
//! A ConfigMap whose file cannot be read does not drop its agent at once:
//! the driver goes on from the last file it read from
//! that ConfigMap, and the pass reports the fault. After a restart it has no
//! last file, and the agent is not served until a file can be read. The
//! last file is kept by agent, not by ConfigMap: an agent stops being served
//! when no ConfigMap names it any more, by its label or by its file. So a
//! ConfigMap that is deleted takes its agent with it only when no other
//! ConfigMap names that agent; when another one does (the ConfigMap renamed,
//! and the new one's file cannot be read yet), the agent goes on from the
//! deleted one's last file until the new one can be read.
//!
//! While a pass cannot take a ConfigMap's file, it says so on every pass,
//! and the leader writes a `FileNotTaken` Event on that ConfigMap once a
//! window ([`crate::events`]), so a stale last file is reminded, not
//! reported once.
//!
//! An agent the door asks about and the driver serves no file of is
//! answered 404 only when the driver knows it does not exist, and otherwise
//! 503 with `Retry-After` ([`Service::missing`]). The driver tells
//! the two apart by the names the last read of the ConfigMaps found, by a
//! ConfigMap's label, its file or the last file it gave, and when that read
//! began: an agent named there is "not read yet" (a new agent before the
//! pass that takes its file, or a file that cannot be read after a
//! restart); an agent named nowhere is gone when the read began at most
//! [`READ_FRESH`] before the question arrived, and otherwise the ConfigMaps
//! are read again first. Before the first read, and when a read fails or
//! does not end within the door's question, it cannot tell, and answers "not
//! read yet".
//!
//! An agent has one ConfigMap. When more than one
//! names it, by its label or by the file it last gave, the driver takes none
//! of their files as new: each is reported as refused, naming the others,
//! and the agent goes on from the last file it was served from, as for a
//! file that cannot be read. Once one ConfigMap is left, it is read again.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use tenir_record::Name;
use tenir_record::agent::template::TEMPLATE_HASH_DIGITS;
use tenir_record::agent::{AGENT_NAME_MAX, DriverFile};
use tenir_substrate::control::{ActorExt, ate};
use tokio::time::Instant;

use crate::Error;
use crate::config::{AgentSource, Refused};
use crate::door::{Missing, READ_FRESH};
use crate::driver::{
    Driver, Made, Reach, TEMPLATE_DELETES_A_PASS, TemplateOutcome, VersionsPass, is_template_of,
};
use crate::events::Reason;
use crate::leader::{Leadership, Lease};

/// How long the loop first waits before it tries a pass again while the
/// files it holds were not read in the present term (the first pass of a
/// term failed, or was given up): the `Retry-After` the door answers a new
/// session with meanwhile ([`crate::door::RETRY_AFTER_SECONDS`]), not the
/// time between passes. Each failure after it in the same term doubles the
/// wait, up to the time between passes.
pub const PASS_RETRY: Duration = Duration::from_secs(crate::door::RETRY_AFTER_SECONDS);

/// The wait before a pass is tried again while the files held were not
/// read in the present term: [`PASS_RETRY`] at the first failure of a
/// term, then twice as long at each one after, up to the time between
/// passes; [`PASS_RETRY`] again in a new term. So an API server that does
/// not answer is asked a few times in the first half minute of a term, then
/// once a pass's interval, as before.
#[derive(Debug)]
struct Backoff {
    term: u64,
    next: Duration,
}

impl Backoff {
    fn new() -> Self {
        Self {
            term: 0,
            next: PASS_RETRY,
        }
    }

    /// The wait after a pass of `term` that left the files unread, at most
    /// `most`.
    fn wait(&mut self, term: u64, most: Duration) -> Duration {
        if self.term != term {
            self.term = term;
            self.next = PASS_RETRY;
        }
        let wait = self.next.min(most);
        self.next = self.next.saturating_mul(2).min(most);
        wait
    }
}

/// What one pass found and did.
#[derive(Debug, Default)]
pub struct Tick {
    /// Whether this replica held the lease. A replica that does not, does
    /// nothing else.
    pub leading: bool,
    /// What became of each agent served, in the order of their names.
    pub agents: Vec<AgentTick>,
    /// The ConfigMaps whose file could not be read or that name an agent
    /// another ConfigMap names too, in the order of their names. Each one's
    /// agent is served from the last file read, when there is one: its
    /// [`AgentTick::from_last_file`] says so.
    pub refused: Vec<Refused>,
}

/// What became of one agent in a pass.
#[derive(Debug)]
pub struct AgentTick {
    pub agent: Name,
    /// The ConfigMap the agent's file comes from.
    pub config_map: String,
    /// The file the pass served the agent from.
    pub file: Arc<DriverFile>,
    /// The ConfigMap's file could not be taken now (it could not be read, or
    /// another ConfigMap names the agent too), and this is the last one that
    /// could.
    pub from_last_file: bool,
    /// What became of each version's template, the ones that cannot be used
    /// among them.
    pub templates: Result<Vec<TemplateOutcome>, Error>,
    /// What became of each session's egress policy, or why the sessions
    /// could not be listed.
    pub reach: Result<Vec<Reach>, String>,
    /// What the pass did about the agent's versions
    /// ([`Driver::versions_pass`]): nothing for an agent served from its
    /// last file, or when the team's actors or templates could not be
    /// listed.
    pub versions: Option<Result<VersionsPass, String>>,
}

/// The last file an agent was served from, and its ConfigMap.
#[derive(Clone)]
struct Last {
    config_map: String,
    file: Arc<DriverFile>,
}

/// A team's driver and where it reads its agents.
pub struct Service<S, L> {
    driver: Arc<Driver<L>>,
    source: S,
    /// The last file each agent was served from, by the agent's name.
    files: Mutex<BTreeMap<Name, Last>>,
    /// The term of the lease whose start was last written as an Event.
    term_said: Mutex<u64>,
    /// Whether a pass has read the agents' ConfigMaps once.
    read_once: AtomicBool,
    /// The agents that the last read of the ConfigMaps found named, by a
    /// ConfigMap's label, its file or the last file it gave, and when that
    /// read began: what tells an agent not read yet from one that does not
    /// exist.
    named: Mutex<Option<Named>>,
    /// One read of the ConfigMaps at a time for the door's questions.
    reading: tokio::sync::Mutex<()>,
    /// The templates of agents no ConfigMap names that the last pass said
    /// it leaves: said again only when they change.
    left_said: Mutex<BTreeSet<String>>,
    /// The templates of agents no ConfigMap names, with no actor on them,
    /// as the last pass of a term found them ([`Service::left_templates`]).
    left_seen: Mutex<LeftSeen>,
    /// The template names of agents that dropped out of the files.
    gone: Mutex<Gone>,
}

/// How many agents that dropped out of the files a replica keeps the
/// template names of: past it, the one that dropped out first is
/// forgotten first, and its templates are left as after a restart.
pub const GONE_AGENTS: usize = 64;

/// How many template names a replica keeps of an agent that dropped out of
/// the files: the first in the order of their names; the rest are left as
/// after a restart.
pub const GONE_NAMES: usize = 16;

/// The template names of each agent that dropped out of the files the
/// passes read (its ConfigMap went, or names it no more), as its last file
/// held them, on this replica, a standby too: what the driver may delete
/// of an agent no ConfigMap names ([`Service::left_templates`]). An agent
/// is forgotten when a ConfigMap names it again, and when Agent Substrate
/// holds none of its templates any more. At most [`GONE_AGENTS`] agents
/// and [`GONE_NAMES`] names each. A restart forgets it all.
#[derive(Default)]
struct Gone {
    /// One more for each agent that drops out, which orders them.
    seq: u64,
    agents: BTreeMap<Name, (u64, BTreeSet<String>)>,
}

/// The templates of agents no ConfigMap names, with no actor on them, that
/// the last pass found in `term`, its read and lists having succeeded.
#[derive(Default)]
struct LeftSeen {
    term: u64,
    templates: BTreeSet<String>,
}

/// The agents a read of the ConfigMaps found named, and when it began.
struct Named {
    began: Instant,
    agents: BTreeSet<Name>,
}

impl<S: AgentSource, L: Lease> Service<S, L> {
    pub fn new(driver: Arc<Driver<L>>, source: S) -> Self {
        Self {
            driver,
            source,
            files: Mutex::new(BTreeMap::new()),
            term_said: Mutex::new(0),
            read_once: AtomicBool::new(false),
            named: Mutex::new(None),
            reading: tokio::sync::Mutex::new(()),
            left_said: Mutex::new(BTreeSet::new()),
            left_seen: Mutex::new(LeftSeen::default()),
            gone: Mutex::new(Gone::default()),
        }
    }

    pub fn driver(&self) -> &Arc<Driver<L>> {
        &self.driver
    }

    pub fn leadership(&self) -> &Arc<Leadership<L>> {
        self.driver.leadership()
    }

    /// The file that `agent` is served from: the last one read. None when no
    /// file of it could be read since this replica started, or its
    /// ConfigMap is gone.
    pub fn agent(&self, agent: &Name) -> Option<Arc<DriverFile>> {
        self.files().get(agent).map(|l| l.file.clone())
    }

    fn files(&self) -> std::sync::MutexGuard<'_, BTreeMap<Name, Last>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps what a read that began at `began` found named, unless a later
    /// read is kept already.
    fn note_named(&self, began: Instant, agents: BTreeSet<Name>) {
        let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        if named.as_ref().is_none_or(|n| n.began <= began) {
            *named = Some(Named { began, agents });
        }
    }

    /// What the last read tells of `agent`, for a question that arrived at
    /// `asked`: named by a ConfigMap, or named by none in a read fresh
    /// enough; `None` when the last read is too old to tell.
    fn told(&self, agent: &Name, asked: Instant) -> Option<Missing> {
        let named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.as_ref()?;
        if named.agents.contains(agent) {
            return Some(Missing::NotRead(
                "a ConfigMap names this agent, and the driver has not taken its file: a pass has not read it yet, or it cannot be read".to_owned(),
            ));
        }
        (named.began + READ_FRESH >= asked).then_some(Missing::Gone)
    }

    /// Why the driver serves no file of `agent`. An agent named by
    /// a ConfigMap in the last read is "not read yet", whatever the
    /// question's time. An agent named by none is gone only when that read
    /// began at most [`READ_FRESH`] before the question arrived; otherwise
    /// the ConfigMaps are read again, one read at a time, and a question
    /// that waited for another's read takes its answer. A read that fails
    /// cannot tell: "not read yet".
    pub async fn missing(&self, agent: &Name, asked: Instant) -> Missing {
        if !self.read_once.load(Ordering::SeqCst) {
            return Missing::NotRead(
                "no pass has read the agents' ConfigMaps since this replica started".to_owned(),
            );
        }
        if let Some(told) = self.told(agent, asked) {
            return told;
        }
        let _one = self.reading.lock().await;
        if let Some(told) = self.told(agent, asked) {
            return told;
        }
        let began = Instant::now();
        match self.source.agents().await {
            Ok(loaded) => {
                let agents = loaded
                    .agents
                    .iter()
                    .map(|f| f.file.agent.clone())
                    .chain(
                        loaded
                            .refused
                            .iter()
                            .filter_map(|r| r.agent.as_deref().and_then(|a| Name::new(a).ok())),
                    )
                    .collect();
                self.note_named(began, agents);
                self.told(agent, asked).unwrap_or_else(|| {
                    Missing::NotRead("the agents' ConfigMaps were read too late to tell".to_owned())
                })
            }
            Err(e) => Missing::NotRead(format!("reading the agents' ConfigMaps: {e}")),
        }
    }

    /// One pass. An agent whose templates cannot be made does not stop the
    /// others, and a version that cannot be used does not stop its agent; the
    /// pass says which, and why.
    ///
    /// A replica that does not hold the lease reads the files too, which
    /// needs no lease, and keeps the last ones, so that a handover is not a
    /// restart for a file that cannot be read. It reports nothing.
    pub async fn tick(&self) -> Result<Tick, Error> {
        // The term the read below begins in, when this replica acts: its
        // files are what a new session and a move are held to in that term
        // ([`Driver::served`]). Read before `acting`, so a term that began
        // in between is newer than the one kept, and waits for the next pass.
        let term = self.leadership().term();
        let acting = self.leadership().acting();
        let read_in = acting.then_some(term);
        let began = Instant::now();
        let loaded = match self.source.agents().await {
            Ok(loaded) => loaded,
            Err(e) => {
                // Two passes in a row that read the ConfigMaps are needed
                // before a template of an agent they do not name goes.
                self.left_seen().templates.clear();
                return Err(e);
            }
        };
        let mut refused = loaded.refused;
        let mut served: Vec<(String, Arc<DriverFile>, bool)> = Vec::new();
        let named_now: BTreeSet<Name>;
        {
            let mut files = self.files();
            // The ConfigMaps that name each agent: by the agent of their
            // file, by their label, or by the last file they gave.
            let mut naming: BTreeMap<Name, BTreeSet<String>> = BTreeMap::new();
            for found in &loaded.agents {
                naming
                    .entry(found.file.agent.clone())
                    .or_default()
                    .insert(found.config_map.clone());
            }
            for r in &refused {
                let by_label = r.agent.as_deref().and_then(|a| Name::new(a).ok());
                let by_last = files
                    .iter()
                    .find(|(_, l)| l.config_map == r.config_map)
                    .map(|(agent, _)| agent.clone());
                for agent in by_label.into_iter().chain(by_last) {
                    naming
                        .entry(agent)
                        .or_default()
                        .insert(r.config_map.clone());
                }
            }

            let mut next = BTreeMap::new();
            for found in loaded.agents {
                let agent = found.file.agent.clone();
                let others: Vec<&str> = naming[&agent]
                    .iter()
                    .map(String::as_str)
                    .filter(|c| *c != found.config_map)
                    .collect();
                if !others.is_empty() {
                    refused.push(Refused {
                        reason: format!(
                            "the ConfigMap{} {} name{} the agent {agent} too, and an agent has one ConfigMap: none of them is read until one is left",
                            if others.len() > 1 { "s" } else { "" },
                            others.join(", "),
                            if others.len() > 1 { "" } else { "s" },
                        ),
                        config_map: found.config_map,
                        agent: Some(agent.as_str().to_owned()),
                    });
                    continue;
                }
                let file = Arc::new(found.file);
                served.push((found.config_map.clone(), file.clone(), false));
                next.insert(
                    agent,
                    Last {
                        config_map: found.config_map,
                        file,
                    },
                );
            }
            // An agent that a ConfigMap still names, and whose file was not
            // taken now, goes on from its last file.
            for agent in naming.keys() {
                if next.contains_key(agent) {
                    continue;
                }
                if let Some(last) = files.get(agent) {
                    served.push((last.config_map.clone(), last.file.clone(), true));
                    next.insert(agent.clone(), last.clone());
                }
            }
            // What moves and opens are held to, on every replica, before
            // this pass or any later one acts.
            self.driver
                .served(next.values().map(|l| l.file.as_ref()), read_in);
            self.note_gone(&files, &next, &naming);
            *files = next;
            named_now = naming.keys().cloned().collect();
            self.note_named(began, naming.into_keys().collect());
        }
        // From now on an agent the door asks about and no file names is not
        // one still to be read.
        self.read_once.store(true, Ordering::SeqCst);
        refused.sort_by(|a, b| a.config_map.cmp(&b.config_map));
        if !acting {
            return Ok(Tick::default());
        }
        served.sort_by(|a, b| (a.1.agent.as_str(), &a.0).cmp(&(b.1.agent.as_str(), &b.0)));
        self.note_lease();
        if let Some(events) = self.driver.events() {
            events.set_config_maps(
                served
                    .iter()
                    .map(|(c, f, _)| (f.agent.as_str().to_owned(), c.clone())),
            );
            for r in &refused {
                let served_from = served
                    .iter()
                    .find(|(c, f, last)| {
                        *last
                            && (*c == r.config_map || r.agent.as_deref() == Some(f.agent.as_str()))
                    })
                    .map(|(c, f, _)| (f.agent.clone(), c.clone()));
                let message = match served_from {
                    Some((agent, from)) => format!(
                        "{}. {agent} is served from the last file read, from ConfigMap {from}",
                        r.reason
                    ),
                    None => format!(
                        "{}. Its agent is not served until a file of it can be taken",
                        r.reason
                    ),
                };
                events.record(
                    crate::events::Object::ConfigMap(r.config_map.clone()),
                    Reason::FileNotTaken,
                    message,
                );
            }
        }
        let mut tick = Tick {
            leading: true,
            agents: Vec::new(),
            refused,
        };
        // One list of the team's actors for the pass, which also corrects
        // the counts of serving sessions the driver keeps in memory.
        let stamp = self.driver.count_stamp();
        let actors = self.driver.actors().await.map_err(|e| e.to_string());
        if let Ok(actors) = &actors {
            self.driver.recount(stamp, actors);
        }
        // One list of the team's templates, for what the pass does about
        // versions no session is left on and retiring agents.
        let held = self.driver.templates().await.map_err(|e| e.to_string());
        for (config_map, file, from_last_file) in served {
            // The lease may have run out during the pass, and come back in a
            // new term: the files were read in the term the pass began in,
            // and the other replica may have acted on newer ones meanwhile.
            if !self.leadership().acting() || self.leadership().term() != term {
                tick.leading = false;
                break;
            }
            let templates = self.driver.ensure_templates_in(&file, term).await;
            if let (Some(events), Ok(done)) = (self.driver.events(), &templates) {
                for t in done {
                    let template = t.template.as_deref().unwrap_or("with no name");
                    match &t.made {
                        Ok(Made::Created) => events.record(
                            events.agent(file.agent.as_str()),
                            Reason::TemplateCreated,
                            format!("created template {template} for version {}", t.version),
                        ),
                        Ok(Made::Existed) => {}
                        Err(why) => events.record(
                            events.agent(file.agent.as_str()),
                            Reason::VersionUnusable,
                            format!(
                                "version {} (template {template}) cannot be used: {why}",
                                t.version
                            ),
                        ),
                    }
                }
            }
            let reach = match &actors {
                Ok(actors) => Ok(self.driver.bring_reach(&file, actors).await),
                Err(e) => Err(e.clone()),
            };
            // Never for an agent whose file this pass could not take: the
            // last file may name templates the ConfigMap no longer does, or
            // a retire mark taken back.
            let versions = match (&actors, &held) {
                _ if from_last_file => None,
                (Ok(actors), Ok(held)) => Some(
                    self.driver
                        .versions_pass(&file, actors, held)
                        .await
                        .map_err(|e| e.to_string()),
                ),
                (Err(e), _) | (_, Err(e)) => Some(Err(e.clone())),
            };
            tick.agents.push(AgentTick {
                agent: file.agent.clone(),
                config_map,
                file,
                from_last_file,
                templates,
                reach,
                versions,
            });
        }
        // The lease may have run out during the last agent's reach.
        if !self.leadership().acting() || self.leadership().term() != term {
            tick.leading = false;
        }
        match (&actors, &held) {
            (Ok(actors), Ok(held)) if tick.leading => {
                self.left_templates(term, &named_now, actors, held).await;
            }
            _ => self.left_seen().templates.clear(),
        }
        if let Some(events) = self.driver.events() {
            events.flush();
        }
        Ok(tick)
    }

    /// The templates of agents that no ConfigMap names any more, as this
    /// pass found them. The team's atespace also holds what is not an
    /// agent's (AX makes a task's template there, named
    /// `<task>-tmpl-<8 hex digits>`, which has an agent template's shape),
    /// so the driver deletes only a template it saw named in an agent's file
    /// itself ([`Gone`]): a trial's draft version, or the versions of an
    /// agent whose file was taken away. Such a template is deleted
    /// ([`Driver::delete_left_template`]) when its agent's name passes the
    /// record's rule for an agent's name, no ConfigMap this pass read names
    /// the agent (by its file, its label or the last file it gave, so a
    /// ConfigMap that cannot be read, or is served from its last file, keeps
    /// its agent's templates), no actor of any state is on it, and the pass
    /// before in the same term, whose read also succeeded, found it so too:
    /// a ConfigMap being replaced, or a pass that could not read, deletes
    /// nothing. At most [`TEMPLATE_DELETES_A_PASS`] a pass.
    ///
    /// Every other template whose name looks like an agent's, of no agent a
    /// ConfigMap names, is left as it is and said in the log when the list
    /// changes, so at most once a pass: a task's template, and an agent's
    /// that neither replica saw in a file, as after both restarted.
    async fn left_templates(
        &self,
        term: u64,
        named: &BTreeSet<Name>,
        actors: &[ate::Actor],
        templates: &[ate::ActorTemplate],
    ) {
        let atespace = self.driver.atespace();
        let held: BTreeSet<&str> = templates
            .iter()
            .filter_map(|t| t.metadata.as_ref())
            .filter(|m| m.atespace == atespace)
            .map(|m| m.name.as_str())
            .collect();
        // What this replica knows to be an agent's, as Agent Substrate
        // still holds it; an agent none of whose templates is left is
        // forgotten, with its lock.
        let known: BTreeMap<String, Name> = {
            let mut gone = self.gone();
            gone.agents.retain(|agent, (_, names)| {
                names.retain(|n| held.contains(n.as_str()));
                let kept = !names.is_empty();
                if !kept {
                    self.driver.forget_lock(agent);
                }
                kept
            });
            gone.agents
                .iter()
                .filter(|(agent, _)| is_agent_name(agent) && !named.contains(*agent))
                .flat_map(|(agent, (_, names))| {
                    names
                        .iter()
                        .filter(|n| is_template_of(agent, n))
                        .map(|n| (n.clone(), agent.clone()))
                })
                .collect()
        };
        let free: BTreeSet<String> = known
            .keys()
            .filter(|name| !actors.iter().any(|a| a.template() == name.as_str()))
            .cloned()
            .collect();
        let due: Vec<String> = {
            let mut seen = self.left_seen();
            let before = if seen.term == term {
                std::mem::take(&mut seen.templates)
            } else {
                BTreeSet::new()
            };
            *seen = LeftSeen {
                term,
                templates: free.clone(),
            };
            free.intersection(&before)
                .take(TEMPLATE_DELETES_A_PASS)
                .cloned()
                .collect()
        };
        let mut gone = BTreeSet::new();
        for name in due {
            match self
                .driver
                .delete_left_template(&known[&name], &name, term)
                .await
            {
                Ok(true) => {
                    gone.insert(name);
                }
                Ok(false) => {}
                Err(e) => {
                    eprintln!(
                        "tenir session-driver: deleting template {name}, of an agent that no ConfigMap names any more: {e}"
                    );
                    if matches!(e, Error::NotLeader { .. }) {
                        break;
                    }
                }
            }
        }
        // The rest that look like an agent's, of no agent a ConfigMap names.
        let left: BTreeSet<String> = held
            .iter()
            .filter(|name| !gone.contains(**name) && !known.contains_key(**name))
            .filter(|name| {
                name.len()
                    .checked_sub(TEMPLATE_HASH_DIGITS + 1)
                    .and_then(|end| Name::new(&name[..end]).ok())
                    .is_some_and(|a| is_template_of(&a, name) && !named.contains(&a))
            })
            .map(|name| (*name).to_owned())
            .collect();
        let mut said = self.left_said.lock().unwrap_or_else(|e| e.into_inner());
        if *said != left {
            if !left.is_empty() {
                let shown: Vec<&str> = left.iter().take(10).map(String::as_str).collect();
                eprintln!(
                    "tenir session-driver: {} template(s) whose names look like an agent's, of no agent that a ConfigMap names, are left as they are: the driver deletes only the templates it saw in a file of an agent since gone, so these (a task's template made by AX, or an agent's left from before both replicas restarted) stay until someone deletes them by hand: {}{}",
                    left.len(),
                    shown.join(", "),
                    if left.len() > shown.len() {
                        ", …"
                    } else {
                        ""
                    }
                );
            }
            *said = left;
        }
    }

    fn gone(&self) -> std::sync::MutexGuard<'_, Gone> {
        self.gone.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps, for each agent of `before` that is not in `next` (it dropped
    /// out of the files a pass reads), the template names its last file
    /// held; and forgets every agent `named` names again.
    fn note_gone(
        &self,
        before: &BTreeMap<Name, Last>,
        next: &BTreeMap<Name, Last>,
        named: &BTreeMap<Name, BTreeSet<String>>,
    ) {
        let mut gone = self.gone();
        gone.agents.retain(|agent, _| !named.contains_key(agent));
        for (agent, last) in before {
            if next.contains_key(agent) || named.contains_key(agent) {
                continue;
            }
            let names: BTreeSet<String> = last
                .file
                .versions
                .iter()
                // Only a template the driver made from this file: a version
                // whose entry failed to read never had one made.
                .filter(|v| v.template.is_ok())
                .filter_map(|v| v.name.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(GONE_NAMES)
                .collect();
            if names.is_empty() {
                // Nothing of it is kept, so neither is its lock.
                self.driver.forget_lock(agent);
                continue;
            }
            gone.seq += 1;
            let seq = gone.seq;
            gone.agents.insert(agent.clone(), (seq, names));
        }
        while gone.agents.len() > GONE_AGENTS {
            let Some(first) = gone
                .agents
                .iter()
                .min_by_key(|(_, (seq, _))| *seq)
                .map(|(agent, _)| agent.clone())
            else {
                break;
            };
            gone.agents.remove(&first);
            self.driver.forget_lock(&first);
        }
    }

    fn left_seen(&self) -> std::sync::MutexGuard<'_, LeftSeen> {
        self.left_seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes an Event when this replica acts in a term it has not said:
    /// `LeaseTaken` when it took a free lease or one another replica held,
    /// `LeaseLost` when it acts again after its own lease lapsed. At the
    /// first pass of the term, so at most a pass late.
    fn note_lease(&self) {
        let Some(events) = self.driver.events() else {
            return;
        };
        let leadership = self.leadership();
        let term = leadership.term();
        let mut said = self.term_said.lock().unwrap_or_else(|e| e.into_inner());
        if term == 0 || *said == term {
            return;
        }
        *said = term;
        let (reason, message) = match leadership.took_from() {
            Some(other) => (
                Reason::LeaseTaken,
                format!(
                    "this replica acts from term {term}: it took the lease from {other}, which no longer held it (it handed it back, or stopped renewing it)"
                ),
            ),
            None if term == 1 => (
                Reason::LeaseTaken,
                format!("this replica acts from term {term}: it took the free lease"),
            ),
            None => (
                Reason::LeaseLost,
                format!(
                    "this replica's lease lapsed (its renewals failed or had no answer in time, or its node was suspended), and it acts again from term {term}"
                ),
            ),
        };
        events.record(events.lease(), reason, message);
    }

    /// Passes every `every` while this replica runs, beside the loop that
    /// keeps the lease, until `stop` is done. The first pass waits for the
    /// first look at the lease. `on_tick` hears every pass, and
    /// `on_lease_error` every renewal that failed.
    ///
    /// **A pass runs as soon as a term begins**, without waiting for the
    /// rest of `every`, and a pass under way then, whose read began before
    /// the term, is given up for it. Until a pass whose read began in the
    /// present term has served the files, the driver makes no new session
    /// and moves none ([`Driver::served`]); while such a pass fails (the
    /// ConfigMaps cannot be read), it is tried again after [`PASS_RETRY`],
    /// then after twice as long each time, up to `every`. So a change of
    /// leader holds new sessions and moves back until a read in the new term
    /// succeeds: one read when the API server answers. Sessions that exist
    /// answer throughout.
    ///
    /// **A stop is seen at once**, not only between passes: a
    /// pass in flight, a read that hangs included, is given up, which drops
    /// its calls. In this order: the replica stops acting, so readiness falls
    /// and every write of this replica still in flight is given up
    /// ([`Leadership::stop`]); the pass is dropped; then the lease is given
    /// back, within `renew_every`, so that the other replica takes it at its
    /// next look, a second later.
    ///
    /// **A pass that panics** is handled as a stop: the replica stops acting,
    /// hands the lease back, and then the panic goes on.
    pub async fn run(
        &self,
        every: Duration,
        stop: impl Future<Output = ()>,
        mut on_tick: impl FnMut(Result<Tick, Error>),
        on_lease_error: impl FnMut(&Error),
    ) {
        let (stopping, stopped) = tokio::sync::watch::channel(false);
        let lease = self.leadership().run(
            async move {
                let mut stopped = stopped;
                let _ = stopped.wait_for(|s| *s).await;
            },
            on_lease_error,
        );
        let passes = async {
            // A pass that panics stops the replica as a stop does, so that
            // the lease is still handed back; the panic goes on after.
            let passed = AssertUnwindSafe(async {
                let mut backoff = Backoff::new();
                tokio::pin!(stop);
                tokio::select! {
                    biased;
                    () = &mut stop => {}
                    () = self.leadership().first_look() => loop {
                        let term = self.leadership().term();
                        tokio::select! {
                            biased;
                            () = &mut stop => break,
                            tick = self.tick() => on_tick(tick),
                            // A pass under way read nothing of a term that
                            // begins now: the term's own pass begins at once.
                            () = self.leadership().term_after(term) => continue,
                        }
                        let wait = if self.leadership().acting() && !self.driver.files_of_term() {
                            backoff.wait(self.leadership().term(), every)
                        } else {
                            every
                        };
                        tokio::select! {
                            biased;
                            () = &mut stop => break,
                            () = tokio::time::sleep(wait) => {}
                            () = self.leadership().term_after(term) => {}
                        }
                    },
                }
            })
            .catch_unwind()
            .await;
            // The pass in flight, if any, was dropped above.
            self.leadership().stop();
            let _ = stopping.send(true);
            passed
        };
        let ((), passed) = tokio::join!(lease, passes);
        if let Err(panic) = passed {
            std::panic::resume_unwind(panic);
        }
    }
}

impl<S: AgentSource + Send + Sync + 'static, L: Lease> crate::door::Agents for Service<S, L> {
    fn agent(&self, agent: &Name) -> Option<Arc<DriverFile>> {
        Service::agent(self, agent)
    }

    fn missing<'a>(
        &'a self,
        agent: &'a Name,
        asked: Instant,
    ) -> Pin<Box<dyn Future<Output = Missing> + Send + 'a>> {
        Box::pin(Service::missing(self, agent, asked))
    }
}

#[cfg(test)]
mod tests;

/// Whether `agent` passes the record's rule for an agent's name: no `--`,
/// and at most [`AGENT_NAME_MAX`] characters.
fn is_agent_name(agent: &Name) -> bool {
    !agent.as_str().contains("--") && agent.as_str().len() <= AGENT_NAME_MAX
}
