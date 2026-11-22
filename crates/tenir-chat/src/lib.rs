// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper, the agent and the Slack process say to each other. Three
//! processes share these shapes and nothing else: none of them holds
//! another's credential.
//!
//! Every text in here is data. The Slack process escapes it before it
//! reaches a channel.

pub mod answer;
pub mod listing;
pub mod matter;

pub use answer::{Answer, Line, Question, Request, Said};
pub use listing::{Listing, WorkloadLine};
pub use matter::{Asked, Choice, Ended, Given, Matter, MatterKind, Outcome, Waiting};
