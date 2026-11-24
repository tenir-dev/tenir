// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a person may do with Tenir, done in their name through the Git host:
//! declare, accept, run, decide, pin, hold, release, retire, and a new
//! version of a workload. The CLI runs it on the person's machine, and the
//! console's desk runs it for the console. It never runs in the keeper.
//! Every action asks the charter first, so that one it does not allow is
//! refused before any pull request is opened.

pub mod actions;
pub mod host;
pub mod signin;

/// An action the charter does not allow the person.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{login} may not {what}: only {crew} may")]
pub struct Refused {
    pub login: String,
    pub what: String,
    pub crew: String,
}
