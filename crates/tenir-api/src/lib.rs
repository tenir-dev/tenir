// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a person may do with Tenir, done in their name through the Git host:
//! declare, accept, run, decide, pin, hold, release, retire, and a new
//! version of a workload. The CLI runs it on the person's machine, and the
//! Slack process and the console run it for a person who signed in there,
//! where the charter lets them act in their own name. The keeper only
//! builds from it the changes that Tenir prepares in its own name, and
//! never acts in a person's name. Every action asks the charter first, so
//! that one it does not allow is refused before any pull request is
//! opened.

pub mod actions;
pub mod card;
pub mod host;
pub mod leaving;
pub mod model;
pub mod said;
pub mod signin;

/// Nothing failed: what was asked for waits, as the words say.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Waits(pub String);

/// An action the charter does not allow the person.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{login} may not {what}: only {crew} may")]
pub struct Refused {
    pub login: String,
    pub what: String,
    pub crew: String,
}
