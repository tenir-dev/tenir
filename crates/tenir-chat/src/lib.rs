// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper, the agent, the Slack process and the console say to each
//! other. These processes share these shapes and nothing else: none of them
//! holds another's credential.
//!
//! Every text in here is data. The Slack process escapes it before it
//! reaches a channel, and the console before it reaches a page.

pub mod answer;
pub mod listing;
pub mod matter;
pub mod open;
pub mod words;

pub use answer::{Answer, CharterPart, Line, Question, Request, Said};
pub use listing::{Listing, WorkloadLine};
pub use matter::{Asked, Choice, Ended, Given, Matter, MatterKind, Outcome, Waiting};
