// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a team's session driver does in Substrate, one operation at a time
//! (design sections 5, 7 and 19): create the templates the agent's file
//! holds and Substrate lacks, open a session's actor with its egress policy,
//! suspend, revert, and move an actor to another version.
//!
//! The driver builds no template (design 19.2). The renderer wrote each
//! version's template, whole and named, into the agent's file, and the driver
//! creates exactly that. What a version keeps, runs and may use, it takes
//! from that template, never from `settings.versions`: a template's name
//! carries no version, so only the template says what it is. A session's
//! version is the one whose template the session's actor names.
//!
//! A version the driver cannot use costs that version alone (design 19.1):
//! its template could not be read whole, it is for another atespace than the
//! team's, or Substrate holds another template under its name, which the
//! driver does not replace, because a template never changes. The driver
//! creates nothing for that version and opens no new session on it, and its
//! sessions that exist go on.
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

use std::fmt;
use std::sync::Arc;

use tenir_record::Name;
use tenir_record::agent::SessionVersion;
use tenir_record::agent::template::{ActorTemplate, SESSION_DIR};
use tenir_record::agent::{DriverFile, VersionTemplate};
use tenir_record::parse::FieldError;
use tenir_substrate::ControlError;
use tenir_substrate::control::{ActorExt, Control, Durability, ate};

use crate::Error;
use crate::config::said;
use crate::convert::{self, same_files};
use crate::leader::{Leadership, Lease};
use crate::names::{Subject, actor_name, is_session_of};

/// Whether something was made now or was there already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Made {
    Created,
    Existed,
}

/// Why the driver cannot use a version. Each is a verdict for that version
/// alone, which a later slice writes as an Event.
#[derive(Debug, Clone, PartialEq)]
pub enum Unusable {
    /// The driver's read of the file refused the version's template. Each
    /// error's field is a path in the file.
    InFile(Vec<FieldError>),
    /// The template is for another atespace than the team's, and the driver
    /// creates only in its own.
    OtherAtespace { atespace: String },
    /// Substrate holds a template under this name with other content. A
    /// template never changes, so the driver does not replace it.
    Differs { what: String },
    /// Substrate refused to create the template (`InvalidArgument` or
    /// `FailedPrecondition`), with its message. The file and Substrate
    /// disagree on what a template may hold; the next pass asks again.
    Refused { message: String },
}

impl fmt::Display for Unusable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unusable::InFile(errors) => write!(f, "its template in the file: {}", said(errors)),
            Unusable::OtherAtespace { atespace } => write!(
                f,
                "its template is for atespace {atespace:?}, and the driver creates only in its team's"
            ),
            Unusable::Differs { what } => write!(
                f,
                "Agent Substrate holds another template under its name ({what}), and a template is never replaced"
            ),
            Unusable::Refused { message } => {
                write!(f, "Agent Substrate refused its template: {message}")
            }
        }
    }
}

/// Something about a version that the driver serves all the same. Each is a
/// verdict for that version, which a later slice writes as a warning Event.
#[derive(Debug, Clone, PartialEq)]
pub enum Warning {
    /// The version's template and its entry in `settings.versions` disagree
    /// on the image or the kept directories. The driver goes by the template,
    /// which is what Substrate runs; the renderer and the gate would have
    /// refused such a file.
    NotAsSettings { what: String },
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Warning::NotAsSettings { what } => write!(
                f,
                "its template {what}, not what settings.versions says; the driver goes by the template"
            ),
        }
    }
}

/// What became of one version's template.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateOutcome {
    pub version: Name,
    /// The template's name, when the file gives one.
    pub template: Option<String>,
    /// Made now or there already, or why the version cannot be used.
    pub made: Result<Made, Unusable>,
    /// What the driver serves the version with all the same.
    pub warnings: Vec<Warning>,
}

/// What became of a session's egress policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressOutcome {
    Created,
    /// It held other rules than the agent's file gives.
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

    /// Makes sure Substrate holds the template of every version that the
    /// file gives as usable, creating the ones it lacks, and says for each
    /// version what became of it. A version that cannot be used is a verdict
    /// in the list, not an error: the others are served. A retiring agent
    /// gets no template.
    pub async fn ensure_templates(
        &self,
        agent: &DriverFile,
    ) -> Result<Vec<TemplateOutcome>, Error> {
        self.leadership.require()?;
        let mut done = Vec::new();
        if agent.retire {
            return Ok(done);
        }
        for v in &agent.versions {
            let (made, warnings) = match &v.template {
                Err(errors) => (Err(Unusable::InFile(errors.clone())), Vec::new()),
                Ok(t) => {
                    let made = self.ensure_template(t, None).await?;
                    let settings = agent.settings.versions.iter().find(|s| s.name == v.version);
                    (
                        made,
                        settings.map(|s| not_as_settings(s, t)).unwrap_or_default(),
                    )
                }
            };
            done.push(TemplateOutcome {
                version: v.version.clone(),
                template: v.name.clone(),
                made,
                warnings,
            });
        }
        Ok(done)
    }

    /// Makes sure Substrate holds `t` under its name, creating it when it
    /// lacks it, unless the agent is `retiring`: a retiring agent gets no
    /// new template, and its lack is [`Error::Retiring`]. A template
    /// Substrate refuses is a verdict for its version; a transport fault, a
    /// lost lease or a right the driver lacks is an error of the whole call.
    async fn ensure_template(
        &self,
        t: &VersionTemplate,
        retiring: Option<&Name>,
    ) -> Result<Result<Made, Unusable>, Error> {
        let atespace = &t.template.metadata.atespace;
        if *atespace != self.atespace {
            return Ok(Err(Unusable::OtherAtespace {
                atespace: atespace.clone(),
            }));
        }
        let want = convert::template(&t.template).map_err(Error::Invalid)?;
        let same = |held: &ate::ActorTemplate| match convert::differs(&want, held) {
            None => Ok(Made::Existed),
            Some(what) => Err(Unusable::Differs { what }),
        };
        match self.control.get_template(&self.atespace, &t.name).await {
            Ok(held) => return Ok(same(&held)),
            Err(ControlError::NotFound(_)) => {
                if let Some(agent) = retiring {
                    return Err(Error::Retiring {
                        agent: agent.as_str().to_owned(),
                    });
                }
            }
            Err(e) => return Err(e.into()),
        }
        match self.control.create_template(&want).await {
            Ok(_) => Ok(Ok(Made::Created)),
            // Another request made it first.
            Err(ControlError::AlreadyExists(_)) => {
                let held = self.control.get_template(&self.atespace, &t.name).await?;
                Ok(same(&held))
            }
            Err(ControlError::Invalid(message) | ControlError::FailedPrecondition(message)) => {
                Ok(Err(Unusable::Refused { message }))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The usable template of `version`, from the file alone, with no call.
    fn usable<'a>(
        &self,
        agent: &'a DriverFile,
        version: &Name,
    ) -> Result<&'a VersionTemplate, Error> {
        let v = agent
            .versions
            .iter()
            .find(|v| &v.version == version)
            .ok_or_else(|| Error::UnknownVersion {
                agent: agent.agent.as_str().to_owned(),
                version: version.as_str().to_owned(),
            })?;
        v.template
            .as_ref()
            .map_err(|errors| Error::VersionUnusable {
                agent: agent.agent.as_str().to_owned(),
                version: version.as_str().to_owned(),
                why: Unusable::InFile(errors.clone()),
            })
    }

    /// The template of `version`, held by Substrate as the file has it. A
    /// retiring agent gets no new template: its version is ready only when
    /// Substrate holds the template already.
    async fn ready<'a>(
        &self,
        agent: &'a DriverFile,
        version: &Name,
    ) -> Result<&'a VersionTemplate, Error> {
        let t = self.usable(agent, version)?;
        self.ensure_template(t, agent.retire.then_some(&agent.agent))
            .await?
            .map_err(|why| Error::VersionUnusable {
                agent: agent.agent.as_str().to_owned(),
                version: version.as_str().to_owned(),
                why,
            })?;
        Ok(t)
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
    /// except that its egress policy is brought to what the agent's file
    /// gives, or made if a crash lost it between the two calls. The door calls
    /// it once for each session it has not seen, so the reads it makes are not
    /// on the path of every request.
    ///
    /// A new session is refused when the agent is retiring, and when the
    /// version that new sessions get cannot be used.
    pub async fn open_session(
        &self,
        agent: &DriverFile,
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

        if agent.retire {
            return Err(Error::Retiring {
                agent: agent.agent.as_str().to_owned(),
            });
        }
        let max = agent.settings.sessions.max;
        if self.sessions(&agent.agent).await?.len() >= usize::try_from(max).unwrap_or(usize::MAX) {
            return Err(Error::SessionsFull {
                agent: agent.agent.as_str().to_owned(),
                max,
            });
        }
        let template = self.ready(agent, &agent.settings.new_sessions).await?;
        let (actor, created) = match self
            .control
            .create_actor(&self.atespace, &name, &template.name)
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
    async fn ensure_egress(&self, agent: &DriverFile, actor: &str) -> Result<EgressOutcome, Error> {
        let rules = convert::egress_rules(&agent.egress);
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
    async fn session(&self, agent: &DriverFile, actor: &str) -> Result<ate::Actor, Error> {
        if !is_session_of(&agent.agent, actor) {
            return Err(Error::NotASession {
                agent: agent.agent.as_str().to_owned(),
                actor: actor.to_owned(),
            });
        }
        Ok(self.control.get_actor(&self.atespace, actor).await?)
    }

    /// Suspends a session, synchronously when its template keeps files, so
    /// that they are in storage when it returns (design section 7). A
    /// session whose template the file no longer names is suspended
    /// synchronously too, and so is one whose template Substrate holds with
    /// other content than the file's: what it keeps is what Substrate holds.
    /// A request in flight is cut, so callers suspend a session only when
    /// none is.
    pub async fn suspend(&self, agent: &DriverFile, actor: &str) -> Result<ate::Actor, Error> {
        self.leadership.require()?;
        let session = self.session(agent, actor).await?;
        let durability = self.durability(agent, &session).await;
        Ok(self
            .control
            .suspend_actor(&self.atespace, actor, durability)
            .await?)
    }

    /// Returns a crashed session to its last durable snapshot, suspended.
    /// It needs no version, so a session whose template the file no longer
    /// names is reverted too.
    pub async fn revert(&self, agent: &DriverFile, actor: &str) -> Result<ate::Actor, Error> {
        self.leadership.require()?;
        self.session(agent, actor).await?;
        Ok(self.control.revert_actor(&self.atespace, actor).await?)
    }

    /// Points a suspended session at `version`'s template. Substrate keeps its
    /// durable directories and starts its processes again at the next
    /// resume (C8). It refuses unless the session is suspended and the
    /// template has the same volumes and the same volume mounts, and so does
    /// the driver, before it asks: it compares the template the session has
    /// in Substrate with the one the file holds for `version`.
    pub async fn move_to(
        &self,
        agent: &DriverFile,
        actor: &str,
        version: &Name,
    ) -> Result<ate::Actor, Error> {
        self.leadership.require()?;
        let target = self.usable(agent, version)?;
        let session = self.session(agent, actor).await?;
        if session.template() == target.name {
            return Ok(session);
        }
        let state = session.state();
        if state != ate::ActorState::Suspended {
            return Err(Error::NotSuspended {
                actor: actor.to_owned(),
                state: state_text(state),
            });
        }
        let target = self.ready(agent, version).await?;
        let want = convert::template(&target.template).map_err(Error::Invalid)?;
        let current = self
            .control
            .get_template(&self.atespace, session.template())
            .await?;
        if !same_files(&current, &want) {
            return Err(Error::OtherFiles {
                actor: actor.to_owned(),
                template: target.name.clone(),
            });
        }
        Ok(self
            .control
            .point_actor_at(&self.atespace, actor, &target.name)
            .await?)
    }
}

impl<L: Lease> Driver<L> {
    /// How `session` is suspended: as [`durability_for`] says from the file,
    /// and synchronously when Substrate holds the session's template with
    /// other content than the file's, or cannot say what it holds.
    async fn durability(&self, agent: &DriverFile, session: &ate::Actor) -> Durability {
        let durability = durability_for(agent, session);
        if durability == Durability::Synchronous {
            return durability;
        }
        let Some(t) = version_of(agent, session) else {
            return Durability::Synchronous;
        };
        let Ok(want) = convert::template(&t.template) else {
            return Durability::Synchronous;
        };
        match self.control.get_template(&self.atespace, &t.name).await {
            Ok(held) if convert::differs(&want, &held).is_none() => durability,
            _ => Durability::Synchronous,
        }
    }
}

/// Where `t` disagrees with its version's entry in `settings.versions`: the
/// image, and the kept directories in the order of their paths.
fn not_as_settings(settings: &SessionVersion, t: &VersionTemplate) -> Vec<Warning> {
    let mut warnings = Vec::new();
    let image = t.template.containers.first().map(|c| c.image.as_str());
    if image != Some(settings.image.as_str()) {
        warnings.push(Warning::NotAsSettings {
            what: format!("runs the image {}", image.unwrap_or("of no container")),
        });
    }
    let mut kept: Vec<&str> = settings.files.iter().map(|f| f.as_str()).collect();
    kept.sort_unstable();
    if kept.is_empty() {
        kept.push(SESSION_DIR);
    }
    let paths = t.template.durable_paths();
    if paths != kept {
        warnings.push(Warning::NotAsSettings {
            what: format!("keeps {paths:?}"),
        });
    }
    warnings
}

/// The version of `session`: the usable template of the file that the
/// session's actor names. None when the file names no usable template of
/// that name, for a version it no longer holds or one it cannot use.
pub fn version_of<'a>(agent: &'a DriverFile, session: &ate::Actor) -> Option<&'a VersionTemplate> {
    agent
        .versions
        .iter()
        .filter_map(|v| v.template.as_ref().ok())
        .find(|t| t.name == session.template())
}

/// How `session` is suspended, from the file alone: synchronously when its
/// template keeps files, and when its version is not known. The driver also
/// asks Substrate what it holds before it suspends asynchronously.
pub fn durability_for(agent: &DriverFile, session: &ate::Actor) -> Durability {
    match version_of(agent, session) {
        Some(t) if !keeps_files(&t.template) => Durability::Asynchronous,
        _ => Durability::Synchronous,
    }
}

/// Whether a template keeps files: a durable directory other than the empty
/// one that a template of an agent without kept files has (design section 5).
pub fn keeps_files(t: &ActorTemplate) -> bool {
    t.durable_paths() != [SESSION_DIR]
}

fn state_text(state: ate::ActorState) -> String {
    state
        .as_str_name()
        .trim_start_matches("ACTOR_STATE_")
        .to_ascii_lowercase()
}

#[cfg(test)]
pub(crate) mod tests;
