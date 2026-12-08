// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a team's session driver does in Substrate, one operation at a time
//! (spec sections 5 and 7): create the templates Substrate lacks, open a
//! session's actor with its egress policy, suspend, revert, and move an actor
//! to another version.
//!
//! The driver keeps nothing of its own: it asks Substrate for what exists, so
//! every operation can be run again, by this replica or by the other one
//! after a handover, and finds the work done. Every operation that changes
//! Substrate first asks the [`Leadership`] whether this replica holds the
//! lease. Reads do not.
//!
//! Left to other slices, and shaped to join this one: what the door asks (S4b
//! calls [`Driver::open_session`] for a session it has not seen) and the
//! timers (S7 suspends, saves, expires and moves sessions with
//! [`Driver::suspend`], [`Driver::move_to`] and a delete).

use std::sync::Arc;

use tenir_record::Name;
use tenir_record::agent::SessionVersion;
use tenir_substrate::ControlError;
use tenir_substrate::control::{ActorExt, Control, Durability, ate};

use crate::Error;
use crate::config::AgentConfig;
use crate::leader::{Leadership, Lease};
use crate::names::{Subject, actor_name, is_session_of};
use crate::template::{self, Built, same_files};

/// Whether something was made now or was there already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Made {
    Created,
    Existed,
}

/// What became of one version's template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateOutcome {
    pub version: Name,
    pub template: String,
    pub made: Made,
}

/// What became of a session's egress policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressOutcome {
    Created,
    /// It held other rules than the agent's settings give.
    Replaced,
    Unchanged,
}

/// A session, as opened.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    pub actor: ate::Actor,
    /// False when the session existed.
    pub created: bool,
    pub egress: EgressOutcome,
}

/// A team's session driver.
pub struct Driver<L> {
    control: Control,
    atespace: String,
    leadership: Arc<Leadership<L>>,
}

impl<L: Lease> Driver<L> {
    /// The driver of `team`, whose atespace is named for it.
    pub fn new(control: Control, team: &Name, leadership: Arc<Leadership<L>>) -> Self {
        Self {
            control,
            atespace: team.as_str().to_owned(),
            leadership,
        }
    }

    pub fn atespace(&self) -> &str {
        &self.atespace
    }

    pub fn leadership(&self) -> &Arc<Leadership<L>> {
        &self.leadership
    }

    /// Creates the template of every version that Substrate lacks. A
    /// template never changes, so one that exists is left as it is, after a
    /// check that it runs the image and has the limits that its name stands
    /// for.
    pub async fn ensure_templates(
        &self,
        agent: &AgentConfig,
    ) -> Result<Vec<TemplateOutcome>, Error> {
        self.leadership.require()?;
        let mut done = Vec::new();
        for version in &agent.settings.versions {
            let (built, made) = self.ensure_template(&agent.agent, version).await?;
            done.push(TemplateOutcome {
                version: version.name.clone(),
                template: built.name,
                made,
            });
        }
        Ok(done)
    }

    async fn ensure_template(
        &self,
        agent: &Name,
        version: &SessionVersion,
    ) -> Result<(Built, Made), Error> {
        let built = template::build(&self.atespace, agent, version)?;
        match self.control.get_template(&self.atespace, &built.name).await {
            Ok(existing) => {
                check_template(&built, &existing)?;
                return Ok((built, Made::Existed));
            }
            Err(ControlError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
        match self.control.create_template(&built.template).await {
            Ok(_) => Ok((built, Made::Created)),
            // Another request made it first.
            Err(ControlError::AlreadyExists(_)) => {
                let existing = self
                    .control
                    .get_template(&self.atespace, &built.name)
                    .await?;
                check_template(&built, &existing)?;
                Ok((built, Made::Existed))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The actors that are sessions of `agent`. A read: it needs no lease.
    pub async fn sessions(&self, agent: &Name) -> Result<Vec<ate::Actor>, Error> {
        Ok(self
            .control
            .list_actors(&self.atespace)
            .await?
            .into_iter()
            .filter(|a| is_session_of(agent, a.name()))
            .collect())
    }

    /// Opens the session of `subject`: its actor, which starts suspended, and
    /// its egress policy. A session that exists is found and left as it is,
    /// except that its egress policy is brought to what the agent's settings
    /// give, or made if a crash lost it between the two calls. The door calls
    /// it once for each session it has not seen, so the reads it makes are not
    /// on the path of every request.
    pub async fn open_session(
        &self,
        agent: &AgentConfig,
        subject: &Subject<'_>,
    ) -> Result<Opened, Error> {
        self.leadership.require()?;
        let name = actor_name(&agent.agent, subject)?;
        match self.control.get_actor(&self.atespace, &name).await {
            Ok(actor) => {
                let egress = self.ensure_egress(agent, &name).await?;
                return Ok(Opened {
                    actor,
                    created: false,
                    egress,
                });
            }
            Err(ControlError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }

        let max = agent.settings.sessions.max;
        if self.sessions(&agent.agent).await?.len() >= usize::try_from(max).unwrap_or(usize::MAX) {
            return Err(Error::SessionsFull {
                agent: agent.agent.as_str().to_owned(),
                max,
            });
        }
        let version = agent
            .settings
            .version(&agent.settings.new_sessions)
            .ok_or_else(|| Error::UnknownVersion {
                agent: agent.agent.as_str().to_owned(),
                version: agent.settings.new_sessions.as_str().to_owned(),
            })?;
        let (built, _) = self.ensure_template(&agent.agent, version).await?;
        let (actor, created) = match self
            .control
            .create_actor(&self.atespace, &name, &built.name)
            .await
        {
            Ok(actor) => (actor, true),
            // Another request for the same new session was first.
            Err(ControlError::AlreadyExists(_)) => {
                (self.control.get_actor(&self.atespace, &name).await?, false)
            }
            Err(e) => return Err(e.into()),
        };
        let egress = self.ensure_egress(agent, &name).await?;
        Ok(Opened {
            actor,
            created,
            egress,
        })
    }

    /// Brings an actor's egress policy to the agent's rules, making it when
    /// it is not there.
    async fn ensure_egress(
        &self,
        agent: &AgentConfig,
        actor: &str,
    ) -> Result<EgressOutcome, Error> {
        let rules = agent.egress_rules();
        match self.control.get_egress_policy(&self.atespace, actor).await {
            Ok(policy) if policy.rules == rules => return Ok(EgressOutcome::Unchanged),
            Ok(_) => {
                self.control
                    .replace_egress_policy(&self.atespace, actor, &rules)
                    .await?;
                return Ok(EgressOutcome::Replaced);
            }
            Err(ControlError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
        match self
            .control
            .create_egress_policy(&self.atespace, actor, &rules)
            .await
        {
            Ok(_) => Ok(EgressOutcome::Created),
            // Another request made it first.
            Err(ControlError::AlreadyExists(_)) => {
                self.control
                    .replace_egress_policy(&self.atespace, actor, &rules)
                    .await?;
                Ok(EgressOutcome::Replaced)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// One of `agent`'s sessions, as Substrate holds it. Another agent's
    /// actor, or one that is not a session, is refused without a call.
    async fn session(&self, agent: &AgentConfig, actor: &str) -> Result<ate::Actor, Error> {
        if !is_session_of(&agent.agent, actor) {
            return Err(Error::NotASession {
                agent: agent.agent.as_str().to_owned(),
                actor: actor.to_owned(),
            });
        }
        Ok(self.control.get_actor(&self.atespace, actor).await?)
    }

    /// Suspends a session, synchronously when its version keeps files, so
    /// that they are in storage when it returns (spec section 7). A session
    /// whose version the settings no longer hold is suspended synchronously
    /// too. A request in flight is cut, so callers suspend a session only
    /// when none is.
    pub async fn suspend(&self, agent: &AgentConfig, actor: &str) -> Result<ate::Actor, Error> {
        self.leadership.require()?;
        let session = self.session(agent, actor).await?;
        let durability = durability_for(agent, &session);
        Ok(self
            .control
            .suspend_actor(&self.atespace, actor, durability)
            .await?)
    }

    /// Returns a crashed session to its last durable snapshot, suspended.
    pub async fn revert(&self, agent: &AgentConfig, actor: &str) -> Result<ate::Actor, Error> {
        self.leadership.require()?;
        self.session(agent, actor).await?;
        Ok(self.control.revert_actor(&self.atespace, actor).await?)
    }

    /// Points a suspended session at `version`'s template. Substrate keeps its
    /// durable directories and starts its processes again at the next
    /// resume (C8). It refuses unless the session is suspended and the
    /// template has the same volumes and the same volume mounts, and so does
    /// the driver, before it asks.
    pub async fn move_to(
        &self,
        agent: &AgentConfig,
        actor: &str,
        version: &Name,
    ) -> Result<ate::Actor, Error> {
        self.leadership.require()?;
        let target = agent
            .settings
            .version(version)
            .ok_or_else(|| Error::UnknownVersion {
                agent: agent.agent.as_str().to_owned(),
                version: version.as_str().to_owned(),
            })?;
        let session = self.session(agent, actor).await?;
        let built = template::build(&self.atespace, &agent.agent, target)?;
        if session.template() == built.name {
            return Ok(session);
        }
        let state = session.state();
        if state != ate::ActorState::Suspended {
            return Err(Error::NotSuspended {
                actor: actor.to_owned(),
                state: state_text(state),
            });
        }
        let (built, _) = self.ensure_template(&agent.agent, target).await?;
        let current = self
            .control
            .get_template(&self.atespace, session.template())
            .await?;
        if !same_files(&current, &built.template) {
            return Err(Error::OtherFiles {
                actor: actor.to_owned(),
                template: built.name,
            });
        }
        Ok(self
            .control
            .point_actor_at(&self.atespace, actor, &built.name)
            .await?)
    }
}

/// How `session` is suspended: synchronously when its version keeps files,
/// and when the version is not known.
pub fn durability_for(agent: &AgentConfig, session: &ate::Actor) -> Durability {
    let version = agent.settings.versions.iter().find(|v| {
        template::build("", &agent.agent, v)
            .map(|b| b.name == session.template())
            .unwrap_or(false)
    });
    match version {
        Some(v) if v.files.is_empty() => Durability::Asynchronous,
        _ => Durability::Synchronous,
    }
}

/// What a template that exists must still have: the image and the limits
/// that its name stands for. Its hash makes the rest unlikely to differ.
fn check_template(built: &Built, existing: &ate::ActorTemplate) -> Result<(), Error> {
    let differs = |what: &str| Error::TemplateDiffers {
        template: built.name.clone(),
        what: what.to_owned(),
    };
    let image = |t: &ate::ActorTemplate| t.containers.first().map(|c| c.image.clone());
    if image(&built.template) != image(existing) {
        return Err(differs("it runs another image"));
    }
    if built.template.resources != existing.resources {
        return Err(differs("it has other limits"));
    }
    Ok(())
}

fn state_text(state: ate::ActorState) -> String {
    state
        .as_str_name()
        .trim_start_matches("ACTOR_STATE_")
        .to_ascii_lowercase()
}

#[cfg(test)]
pub(crate) mod tests;
