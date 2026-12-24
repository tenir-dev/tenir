// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a fetch says to the keeper: how far it is, a line in its log, and why
//! it failed, its last line and its container's termination message. Each is
//! JSON after [`RESULT_PREFIX`], written and read here.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tenir_packs::render::model_fetch::FETCH_NOT_AGAIN;

/// What a line for the keeper starts with. The others are for people.
pub const RESULT_PREFIX: &str = "tenir-model-fetch: ";

/// The exit status of a fetch that failed for something a new try can mend.
pub const EXIT_TRY_AGAIN: u8 = 75;
/// The one of a fetch that fails the same way until someone changes
/// something. The Job tries no more after it.
pub const EXIT_NOT_AGAIN: u8 = FETCH_NOT_AGAIN;
/// The one of a fetch that was told to stop, as SIGTERM leaves it. It is not
/// 0: the Job would count the files as fetched.
pub const EXIT_STOPPED: u8 = 143;

/// How much of the files is in the volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    /// The bytes that are there.
    pub there: u64,
    /// The bytes of all the files.
    pub total: u64,
}

impl Progress {
    /// The line that a fetch writes to its log.
    pub fn line(&self) -> String {
        line(self)
    }

    /// The last one in a log.
    pub fn read(log: &str) -> Option<Self> {
        read(log)
    }
}

/// Why a fetch failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failed {
    #[serde(rename = "failed")]
    pub kind: Kind,
    /// One sentence for a person, with what to do next. It holds no token and
    /// no address of a file.
    pub why: String,
}

impl Failed {
    pub(super) fn new(kind: Kind, why: impl Into<String>) -> Self {
        Self {
            kind,
            why: why.into(),
        }
    }

    /// It was told to stop, as when its node is drained.
    pub fn stopped() -> Self {
        Self::new(
            Kind::Stopped,
            "the fetch was told to stop before every file was there: the next fetch goes on from what is in the volume",
        )
    }

    /// The line that a fetch ends with, also as its termination message.
    pub fn line(&self) -> String {
        line(self)
    }

    /// The last one in a log, or the one in a termination message.
    pub fn read(log: &str) -> Option<Self> {
        read(log)
    }
}

/// What kind of failure it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// The command was not started as the fetch's Job starts it.
    Arguments,
    /// The source is none that Tenir fetches from, or names no commit.
    Source,
    /// The files are for some accounts only, and the fetch has no token.
    TokenMissing,
    /// The hub does not accept the token.
    TokenRefused,
    /// The token's account has no access to the files.
    NoAccess,
    /// The repository or its commit is not there, or it is private.
    Gone,
    /// The repository does not hold what Tenir serves a model from.
    Unusable,
    /// A file came twice with other content than the hub lists.
    Mismatch,
    /// The hub gave no answer that can be used.
    NoAnswer,
    /// The hub asks to be asked less often.
    SlowDown,
    /// The volume has no room for the files.
    VolumeFull,
    /// The fetch may not write to the volume.
    VolumeClosed,
    /// Something that is not Tenir's is where Tenir's files go.
    InTheWay,
    /// The volume failed in another way.
    Volume,
    /// It was told to stop.
    Stopped,
    /// Another try of the same fetch has started since, and goes on.
    Overtaken,
    /// A fault in Tenir itself.
    Tenir,
}

impl Kind {
    /// Whether it ends once ops have mended something outside the record: a
    /// Secret, an access or a volume.
    pub fn is_for_ops(self) -> bool {
        matches!(
            self,
            Self::TokenMissing
                | Self::TokenRefused
                | Self::NoAccess
                | Self::Gone
                | Self::VolumeFull
                | Self::VolumeClosed
                | Self::InTheWay
        )
    }

    /// Whether the same fetch can work when it is only tried again. When it
    /// is false, someone has to change something first.
    pub fn can_pass(self) -> bool {
        match self {
            Self::NoAnswer
            | Self::SlowDown
            | Self::Volume
            | Self::Stopped
            | Self::Overtaken
            | Self::Tenir => true,
            Self::Arguments
            | Self::Source
            | Self::TokenMissing
            | Self::TokenRefused
            | Self::NoAccess
            | Self::Gone
            | Self::Unusable
            | Self::Mismatch
            | Self::VolumeFull
            | Self::VolumeClosed
            | Self::InTheWay => false,
        }
    }

    /// The exit status of a fetch that fails so. It says whether to try again
    /// also where the termination message is lost.
    pub fn exit(self) -> u8 {
        match self {
            Self::Stopped => EXIT_STOPPED,
            kind if kind.can_pass() => EXIT_TRY_AGAIN,
            _ => EXIT_NOT_AGAIN,
        }
    }
}

fn line(said: &impl Serialize) -> String {
    let json = serde_json::to_string(said);
    let json = json.unwrap_or_else(|e| unreachable!("numbers and text are JSON: {e}"));
    format!("{RESULT_PREFIX}{json}")
}

fn read<T: DeserializeOwned>(log: &str) -> Option<T> {
    log.lines()
        .rev()
        .find_map(|l| serde_json::from_str(l.trim().strip_prefix(RESULT_PREFIX)?).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_says_how_far_a_fetch_is_and_why_it_failed() {
        let at = |there| Progress { there, total: 29 };
        let failed = Failed::new(Kind::VolumeFull, "it is \"full\"\nand more");
        let log = format!(
            "{}\n{}\nHugging Face says {{\"there\":1}}\n{}\n",
            at(3).line(),
            at(12).line(),
            failed.line()
        );
        assert_eq!(log.lines().count(), 4);
        assert_eq!(Progress::read(&log), Some(at(12)));
        assert_eq!(Failed::read(&log), Some(failed));
        assert_eq!(
            at(12).line(),
            r#"tenir-model-fetch: {"there":12,"total":29}"#
        );
        for none in ["", "tenir-model-fetch: ", r#"{"there":12,"total":29}"#] {
            assert_eq!(Progress::read(none), None, "{none}");
            assert_eq!(Failed::read(none), None, "{none}");
        }
        assert_eq!(
            Failed::stopped().line(),
            r#"tenir-model-fetch: {"failed":"stopped","why":"the fetch was told to stop before every file was there: the next fetch goes on from what is in the volume"}"#
        );
    }

    #[test]
    fn the_exit_status_says_whether_to_try_again() {
        assert_eq!(Kind::NoAnswer.exit(), EXIT_TRY_AGAIN);
        assert_eq!(Kind::Gone.exit(), EXIT_NOT_AGAIN);
        assert_eq!(Kind::Stopped.exit(), EXIT_STOPPED);
        assert!(Kind::Stopped.can_pass());
    }
}
