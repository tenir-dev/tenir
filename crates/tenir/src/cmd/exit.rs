// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a command's exit status says, the same on every command, so that a
//! script tells a failure from a wait without reading words. The CLI
//! reference has the same table, and a test holds the commands to it.

/// It is not done, and it waits on nobody's word: something is to be put
/// right, or it is run again once Tenir or GitHub has caught up.
pub const FAILED: u8 = 1;
/// Nothing failed: it waits on a person, and the last lines say on what.
pub const WAITS: u8 = 2;
/// The command line does not parse: `EX_USAGE` of sysexits.h.
pub const USAGE: u8 = 64;
/// A command that judges could not read what to judge: `EX_NOINPUT` of
/// sysexits.h. Its 1 is a verdict, and this is none.
pub const UNREAD: u8 = 66;

/// Why a command that judges gave no verdict.
#[derive(Debug, thiserror::Error)]
#[error("{0:#}")]
pub struct Unread(pub anyhow::Error);

/// The status that an error ends a command with.
pub fn of(error: &anyhow::Error) -> u8 {
    for cause in error.chain() {
        if cause.is::<Unread>() {
            return UNREAD;
        }
        if cause.is::<tenir_api::Waits>()
            || matches!(
                cause.downcast_ref::<tenir_githost::Error>(),
                Some(tenir_githost::Error::Waits { .. })
            )
            || cause
                .downcast_ref::<tenir_api::said::WaitsAlready>()
                .is_some_and(|waits| waits.same)
        {
            return WAITS;
        }
    }
    FAILED
}

/// As [`Unread`], for `?`.
pub trait OrUnread<T> {
    fn or_unread(self) -> anyhow::Result<T>;
}

impl<T> OrUnread<T> for anyhow::Result<T> {
    fn or_unread(self) -> anyhow::Result<T> {
        self.map_err(|e| Unread(e).into())
    }
}
