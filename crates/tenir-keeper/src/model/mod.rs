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
//! [`fetch`] is what brings the files themselves into a volume.

mod cache;
mod config;
pub mod fetch;
pub mod hub;
#[cfg(test)]
mod in_memory;
pub mod inspect;
mod known;
pub mod refusal;
pub mod source;
#[cfg(test)]
mod tests;
mod tokenizer;
mod weights;

pub use cache::{CacheType, Kept, KvCache};
pub use hub::Hub;
pub use inspect::{Checkpoint, Fit, Node, Traffic, fit, read};
pub use refusal::{Code, Missing, Refusal};
pub use source::{File, Source, SourceError};
