// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Tenir in Slack. A team creates its own Slack app from the manifest Tenir
//! ships, and this crate speaks to Slack with that app's two tokens: it
//! posts and changes Tenir's messages, reads a thread Tenir was mentioned
//! in, and keeps the socket that Slack sends mentions and clicks through.
//!
//! Nothing here reaches a cluster or holds a model key. Text that comes
//! from Slack is data, and text that goes to Slack is escaped first.

/// One line of the Slack process's log, on standard error: what it did,
/// with Slack's ids. Never what a person wrote, and never a token. Defined
/// before the modules, so that each of them has it.
macro_rules! note {
    ($($arg:tt)*) => {
        eprintln!("tenir slack: {}", format_args!($($arg)*))
    };
}

pub mod answers;
pub mod api;
pub mod asks;
pub mod escape;
pub mod events;
pub mod keeper;
pub mod ledger;
pub mod matters;
pub mod mention;
pub mod messages;
pub mod people;
pub mod process;
pub mod socket;
