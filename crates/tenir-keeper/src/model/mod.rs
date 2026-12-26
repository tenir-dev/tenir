// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A model's checkpoint: what its files say about it, and whether it fits
//! the GPUs it may use. Reading it takes no GPU and runs nothing of the
//! checkpoint: Tenir reads the list of files, the configuration, and the
//! weights' index or header, each up to a largest size.
//!
//! A checkpoint that cannot be served ends in a [`Refusal`], whose text is
//! for the team that declared the model.
//!
//! What Tenir does with one is in four parts: it reads the checkpoint of an
//! open declaration ([`reads`]), chooses the GPUs ([`size`]), fills in the
//! file ([`complete`]) and says it all in its card, or asks for what only
//! the team knows ([`card`]). [`declared`] does so on every tick.
//!
//! Once it is accepted, [`place`] puts it on the platform and [`fetching`]
//! runs the Job that brings its files into a volume, by the command
//! [`fetch`]. [`on_cluster`] is what both see of the cluster. While its server
//! is not ready, `server` says what that waits for, in the words of
//! `last_words` once it ended, and `stopped` takes one down that does not
//! come up and asks its team. [`proof`] is what says
//! whether a version keeps the model's promises, and [`live`] what says
//! whether its callers get them. `shape` holds the calls that its team
//! described against those that come, and proposes others.

mod beside;
pub mod blanks;
mod cache;
pub mod card;
pub mod complete;
mod config;
pub mod declared;
pub mod fetch;
pub mod fetching;
pub mod held;
pub mod hub;
#[cfg(test)]
mod in_memory;
pub mod inspect;
mod known;
mod last_words;
pub mod live;
pub mod on_cluster;
pub mod place;
pub mod proof;
mod proving;
mod reading;
pub mod reads;
pub mod refusal;
pub mod scale;
mod server;
mod shape;
pub mod size;
pub mod source;
mod stopped;
#[cfg(test)]
mod tests;
mod tokenizer;
mod weights;

pub use cache::{CacheType, Kept, KvCache};
pub use declared::Declared;
pub use hub::Hub;
pub use inspect::{Checkpoint, Fit, Node, Traffic, fit, read};
pub(crate) use proving::{prometheus, renewed};
pub use refusal::{Code, Missing, Refusal};
pub use source::{File, Source, SourceError};
