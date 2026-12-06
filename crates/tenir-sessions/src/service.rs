// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One pass of a team's session driver over its agents: while this replica
//! holds the lease, read the agents' ConfigMaps and create the templates that
//! Substrate lacks. The `tenir session-driver` mode runs it every half
//! minute, beside the loop that renews the lease.
//!
//! A pass changes nothing that is already as the settings say, so it can run
//! as often as it likes and after any handover.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tenir_record::Name;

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
    /// What became of each agent's templates.
    pub agents: Vec<AgentTick>,
    /// The ConfigMaps that could not be used.
    pub refused: Vec<Refused>,
}

/// What became of one agent in a pass.
#[derive(Debug)]
pub struct AgentTick {
    pub agent: Name,
    pub templates: Result<Vec<TemplateOutcome>, Error>,
}

/// A team's driver and where it reads its agents.
pub struct Service<S, L> {
    driver: Arc<Driver<L>>,
    source: S,
}

impl<S: AgentSource, L: Lease> Service<S, L> {
    pub fn new(driver: Arc<Driver<L>>, source: S) -> Self {
        Self { driver, source }
    }

    pub fn driver(&self) -> &Arc<Driver<L>> {
        &self.driver
    }

    pub fn leadership(&self) -> &Arc<Leadership<L>> {
        self.driver.leadership()
    }

    /// One pass. An agent whose templates cannot be made does not stop the
    /// others; the pass says which, and why.
    pub async fn tick(&self) -> Result<Tick, Error> {
        if !self.leadership().acting() {
            return Ok(Tick::default());
        }
        let loaded = self.source.agents().await?;
        let mut tick = Tick {
            leading: true,
            agents: Vec::new(),
            refused: loaded.refused,
        };
        for agent in &loaded.agents {
            // The lease may have run out during the pass.
            if !self.leadership().acting() {
                tick.leading = false;
                break;
            }
            tick.agents.push(AgentTick {
                agent: agent.agent.clone(),
                templates: self.driver.ensure_templates(agent).await,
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
