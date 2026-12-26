// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The proof of a model's version: whether it keeps what the model promises,
//! before a caller reaches it.
//!
//! What a proof sends is made in [`tenir_packs::render::model_proof`], and so
//! is the Job that sends it. Here is the rest: what the Job does ([`mod@run`]),
//! what it says to the keeper ([`report`]), what that says of the version
//! ([`mod@verdict`]), and what the record keeps of it ([`evidence`]). The keeper
//! starts the Jobs, and acts on what they say, in `super::proving`.

pub mod evidence;
pub mod report;
pub mod run;
#[cfg(test)]
mod tests;
pub mod verdict;

pub use evidence::{
    Proof, Ran, a_minute, carried, entry, entry_id, given_up, gpu_seconds_of, held,
};
pub use report::{Done, Ended, Failed, Kind, Measured, Said, Sent, Without};
pub use run::{Asked, run};
pub use verdict::{Verdict, verdict};
