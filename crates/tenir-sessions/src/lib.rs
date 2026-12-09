// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The session driver's core (spec sections 5 to 7): what a team's driver
//! does in Agent Substrate for the agents that serve one actor per session
//! or tenant.
//!
//! | Module | What it holds |
//! | --- | --- |
//! | [`names`] | The names of actors, and who an actor serves |
//! | [`config`] | What the driver reads: the agent's ConfigMap, with the agent's file in it |
//! | [`convert`] | The agent's file's template and egress rules as Substrate's messages |
//! | [`leader`] | The lease, so that only one of two replicas acts |
//! | [`driver`] | Create templates and sessions; suspend, revert and move one |
//! | [`service`] | A pass over the team's agents, for the `tenir session-driver` mode |
//!
//! It makes everything through [`tenir_substrate::Control`], as the team's
//! editor, and keeps nothing of its own: Substrate holds the sessions.
//!
//! The rest of the driver joins this core without changing it:
//!
//! - **The door's answers** (slice S4b): servers for Envoy's external
//!   authorisation and access log, which decide a request from its token and
//!   call [`Driver::open_session`] for a session they have not seen. They
//!   answer "not ready" while [`Leadership::acting`] is false.
//! - **Lifecycle** (slice S7): idle suspension, saves, draining workers,
//!   reverts after crashes, expiry and moving sessions to a new version,
//!   timed on a clock the tests set. They call [`Driver::suspend`],
//!   [`Driver::revert`] and [`Driver::move_to`], and need the delete and the
//!   in-flight counts that S7 adds.

pub mod config;
pub mod convert;
pub mod driver;
mod error;
pub mod leader;
pub mod names;
pub mod service;

#[cfg(test)]
pub(crate) mod testing;

pub use config::{AgentSource, ConfigMaps, Found, Loaded, Refused};
pub use driver::{Driver, EgressOutcome, Made, Opened, TemplateOutcome, Unusable, Warning};
pub use error::Error;
pub use leader::{KubeLease, Leadership, Lease, Role, Timing};
pub use names::Subject;
pub use service::{Service, Tick};
