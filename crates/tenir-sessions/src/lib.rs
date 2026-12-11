// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The session driver's core (spec sections 5 to 7): what a team's driver
//! does in Agent Substrate for the agents that serve one actor per session
//! or tenant.
//!
//! | Module | What it holds |
//! | --- | --- |
//! | [`caller`] | Who is asking: the caller the door's verified claims name |
//! | [`ask`] | What the door asks, the rules, and the answer each failure is for |
//! | [`names`] | The names of actors, and who an actor serves |
//! | [`config`] | What the driver reads: the agent's ConfigMap, with the agent's file in it |
//! | [`convert`] | The agent's file's template and egress rules as Substrate's messages |
//! | [`leader`] | The lease, so that only one of two replicas acts |
//! | [`driver`] | Create templates and sessions; suspend, revert and move one |
//! | [`service`] | A pass over the team's agents, for the `tenir session-driver` mode |
//! | [`door`] | The server on the driver's port that answers the door |
//! | [`events`] | The Kubernetes Events the driver writes, bounded |
//!
//! It makes everything through [`tenir_substrate::Control`], as the team's
//! editor, and keeps nothing of its own: Substrate holds the sessions.
//!
//! The door's answers are [`door`]: the server for Envoy's external
//! authorisation, its access log and gRPC's health check, on the driver's
//! port. It makes the caller from the door's verified claims
//! ([`VerifiedCaller::from_door`]), asks with an [`Ask`], and calls
//! [`Driver::admit`], [`Driver::find_session`] and [`Driver::open_session`],
//! whose every failure says its answer ([`OpenError::answer`]). It refuses
//! every question while [`Leadership::acting`] is false.
//!
//! The rest of the driver joins this core without changing it:
//!
//! - **Lifecycle**: idle suspension, saves, draining workers, reverts after
//!   crashes, expiry, the idle delete of candidate sessions and moving
//!   sessions to a new version, timed on a clock the tests set. They call
//!   [`Driver::suspend`], [`Driver::revert`], [`Driver::move_to`],
//!   [`Driver::candidate_sessions`] and [`Driver::delete_candidate`], and
//!   read the requests in flight that the door's server counts
//!   ([`door::Door::in_flight`], [`door::Door::quiet_since`]).

pub mod ask;
pub mod caller;
pub mod config;
pub mod convert;
pub mod door;
pub mod driver;
mod error;
pub mod events;
pub mod leader;
pub mod names;
pub mod service;

#[cfg(test)]
pub(crate) mod testing;

pub use ask::{Admitted, Answer, Ask, BadRequest, OpenError, Refusal, Route};
pub use caller::{
    ACTOR_CLAIMS, ACTOR_TOKEN_LONGEST_SECONDS, CallerKind, DoorClaims, Issuer, POD_CLAIMS,
    POD_TOKEN_LONGEST_SECONDS, TokenClaims, VerifiedCaller,
};
pub use config::{AgentSource, ConfigMaps, Found, Loaded, Refused};
pub use driver::{
    CandidateSession, Deleted, Driver, EgressOutcome, Made, Opened, Reach, ReachOutcome, RevertFor,
    Reverted, SessionNews, SuspendFor, Suspended, TemplateOutcome, Unusable, Warning, Whole,
};
pub use error::Error;
pub use events::{Events, KubeEvents};
pub use leader::{KubeLease, Leadership, Lease, Role, Timing};
pub use names::Subject;
pub use service::{Service, Tick};
