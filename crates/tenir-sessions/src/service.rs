// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One pass of a team's session driver over its agents: while this replica
//! holds the lease, read the agents' ConfigMaps and make sure Substrate holds
//! the templates their files give. The `tenir session-driver` mode runs it
//! every half minute, beside the loop that renews the lease.
//!
//! A pass changes nothing that is already as the files say, so it can run
//! as often as it likes and after any handover.
//!
//! A ConfigMap whose file cannot be read does not drop its agent at once
//! (design section 19.1): the driver goes on from the last file it read from
//! that ConfigMap, and the pass reports the fault. After a restart it has no
//! last file, and the agent is not served until a file can be read. A
//! ConfigMap that is gone takes its agent with it.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tenir_record::Name;
use tenir_record::agent::DriverFile;

use crate::Error;
use crate::config::{AgentSource, Refused};
use crate::driver::{Driver, TemplateOutcome};
use crate::leader::{Leadership, Lease};

/// What one pass found and did.
#[derive(Debug, Default)]
pub struct Tick {
    /// Whether this replica held the lease. A replica that does not, does
    /// nothing else.
    pub leading: bool,
    /// What became of each agent served, in the order of their names.
    pub agents: Vec<AgentTick>,
    /// The ConfigMaps whose file could not be read. Each one's agent is
    /// served from the last file read, when there is one: its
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
    /// The ConfigMap's file could not be read now, and this is the last one
    /// that could.
    pub from_last_file: bool,
    /// What became of each version's template, the ones that cannot be used
    /// among them.
    pub templates: Result<Vec<TemplateOutcome>, Error>,
}

/// A team's driver and where it reads its agents.
pub struct Service<S, L> {
    driver: Arc<Driver<L>>,
    source: S,
    /// The last file read from each ConfigMap, by the ConfigMap's name.
    files: Mutex<BTreeMap<String, Arc<DriverFile>>>,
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
        self.files().values().find(|f| &f.agent == agent).cloned()
    }

    fn files(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<DriverFile>>> {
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
        let mut served: Vec<(String, Arc<DriverFile>, bool)> = Vec::new();
        {
            let mut files = self.files();
            let mut next = BTreeMap::new();
            for found in loaded.agents {
                let file = Arc::new(found.file);
                served.push((found.config_map.clone(), file.clone(), false));
                next.insert(found.config_map, file);
            }
            for r in &loaded.refused {
                if let Some(last) = files.get(&r.config_map) {
                    served.push((r.config_map.clone(), last.clone(), true));
                    next.insert(r.config_map.clone(), last.clone());
                }
            }
            *files = next;
        }
        if !acting {
            return Ok(Tick::default());
        }
        served.sort_by(|a, b| (a.1.agent.as_str(), &a.0).cmp(&(b.1.agent.as_str(), &b.0)));
        let mut tick = Tick {
            leading: true,
            agents: Vec::new(),
            refused: loaded.refused,
        };
        for (config_map, file, from_last_file) in served {
            // The lease may have run out during the pass.
            if !self.leadership().acting() {
                tick.leading = false;
                break;
            }
            let templates = self.driver.ensure_templates(&file).await;
            tick.agents.push(AgentTick {
                agent: file.agent.clone(),
                config_map,
                file,
                from_last_file,
                templates,
            });
        }
        Ok(tick)
    }

    /// Passes every `every` while this replica runs, beside the loop that
    /// renews the lease, until `stop` is done; then the lease is given back,
    /// so that the other replica takes over at once. The first pass waits
    /// for the first renewal. `on_tick` hears every pass, and
    /// `on_lease_error` every renewal that failed.
    pub async fn run(
        &self,
        every: Duration,
        stop: impl Future<Output = ()>,
        mut on_tick: impl FnMut(Result<Tick, Error>),
        mut on_lease_error: impl FnMut(&Error),
    ) {
        if let Err(e) = self.leadership().renew().await {
            on_lease_error(&e);
        }
        let (stopped, wait) = tokio::sync::oneshot::channel::<()>();
        let lease = self.leadership().run(
            async {
                let _ = wait.await;
            },
            on_lease_error,
        );
        let passes = async {
            tokio::pin!(stop);
            loop {
                on_tick(self.tick().await);
                tokio::select! {
                    () = &mut stop => break,
                    () = tokio::time::sleep(every) => {}
                }
            }
            let _ = stopped.send(());
        };
        tokio::join!(lease, passes);
    }
}

#[cfg(test)]
mod tests;
