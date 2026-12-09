// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One pass of a team's session driver over its agents: while this replica
//! holds the lease, read the agents' ConfigMaps, make sure Substrate holds
//! the templates their files give, and bring every session's egress policy
//! to its agent's rules (design 19.12), so that a changed reach, a narrowed
//! one included, holds for every session, running or suspended, within one
//! pass. The `tenir session-driver` mode runs it every half minute, beside the
//! loop that renews the lease.
//!
//! The cost of a pass, for `V` versions and `N` sessions in all: one
//! `GetActorTemplate` for each version (and a create for each one Substrate
//! lacks), one `ListActors` for the team (one call for each page), and one
//! `GetActorEgressPolicy` for each session. Only a session whose policy
//! differs costs two calls more (a read and an `UpdateActorEgressPolicy`),
//! and one whose policy is missing one more (`CreateActorEgressPolicy`). So
//! `V + N + 1` calls when nothing changed. The sessions' reads run with at
//! most [`crate::driver::REACH_IN_FLIGHT`] in flight: at 5,000 sessions and
//! 10 ms a call, a pass takes about 3 s, where one read after another took
//! about 50 s, past the half minute between passes.
//!
//! A pass changes nothing that is already as the files say, so it can run
//! as often as it likes and after any handover.
//!
//! A ConfigMap whose file cannot be read does not drop its agent at once
//! (design section 19.1): the driver goes on from the last file it read from
//! that ConfigMap, and the pass reports the fault. After a restart it has no
//! last file, and the agent is not served until a file can be read. A
//! ConfigMap that is gone takes its agent with it.
//!
//! An agent has one ConfigMap (design section 19.1). When more than one
//! names it, by its label or by the file it last gave, the driver takes none
//! of their files as new: each is reported as refused, naming the others,
//! and the agent goes on from the last file it was served from, as for a
//! file that cannot be read. Once one ConfigMap is left, it is read again.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use tenir_record::Name;
use tenir_record::agent::DriverFile;

use crate::Error;
use crate::config::{AgentSource, Refused};
use crate::driver::{Driver, Reach, TemplateOutcome};
use crate::leader::{Leadership, Lease};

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
}

impl<S: AgentSource, L: Lease> Service<S, L> {
    pub fn new(driver: Arc<Driver<L>>, source: S) -> Self {
        Self {
            driver,
            source,
            files: Mutex::new(BTreeMap::new()),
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

    /// One pass. An agent whose templates cannot be made does not stop the
    /// others, and a version that cannot be used does not stop its agent; the
    /// pass says which, and why.
    ///
    /// A replica that does not hold the lease reads the files too, which
    /// needs no lease, and keeps the last ones, so that a handover is not a
    /// restart for a file that cannot be read. It reports nothing.
    pub async fn tick(&self) -> Result<Tick, Error> {
        let acting = self.leadership().acting();
        let loaded = self.source.agents().await?;
        let mut refused = loaded.refused;
        let mut served: Vec<(String, Arc<DriverFile>, bool)> = Vec::new();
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
            *files = next;
        }
        refused.sort_by(|a, b| a.config_map.cmp(&b.config_map));
        if !acting {
            return Ok(Tick::default());
        }
        served.sort_by(|a, b| (a.1.agent.as_str(), &a.0).cmp(&(b.1.agent.as_str(), &b.0)));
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
        for (config_map, file, from_last_file) in served {
            // The lease may have run out during the pass.
            if !self.leadership().acting() {
                tick.leading = false;
                break;
            }
            let templates = self.driver.ensure_templates(&file).await;
            let reach = match &actors {
                Ok(actors) => Ok(self.driver.bring_reach(&file, actors).await),
                Err(e) => Err(e.clone()),
            };
            tick.agents.push(AgentTick {
                agent: file.agent.clone(),
                config_map,
                file,
                from_last_file,
                templates,
                reach,
            });
        }
        // The lease may have run out during the last agent's reach.
        if !self.leadership().acting() {
            tick.leading = false;
        }
        Ok(tick)
    }

    /// Passes every `every` while this replica runs, beside the loop that
    /// keeps the lease, until `stop` is done. The first pass waits for the
    /// first look at the lease. `on_tick` hears every pass, and
    /// `on_lease_error` every renewal that failed.
    ///
    /// **A stop is seen at once** (design 19.9), not only between passes: a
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
                tokio::pin!(stop);
                tokio::select! {
                    biased;
                    () = &mut stop => {}
                    () = self.leadership().first_look() => loop {
                        tokio::select! {
                            biased;
                            () = &mut stop => break,
                            tick = self.tick() => on_tick(tick),
                        }
                        tokio::select! {
                            biased;
                            () = &mut stop => break,
                            () = tokio::time::sleep(every) => {}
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

#[cfg(test)]
mod tests;
