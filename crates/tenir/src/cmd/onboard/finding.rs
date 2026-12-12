// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What a probe found. Each finding is `found`, `missing` or `choose`, or
//! `unknown` when it could not be read; a `missing` says in one line how to
//! fix it, and who does: the person, or a step of `tenir onboard`.

use serde::Serialize;

/// The three probes, which run together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Probe {
    Github,
    Cluster,
    Registry,
}

impl Probe {
    pub fn title(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Cluster => "Cluster",
            Self::Registry => "Registry",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// There, and fit for what onboarding needs.
    Found,
    /// Not there, or not fit; `fix` says how.
    Missing,
    /// More than one fits: `choice` names the default and the others.
    Choose,
    /// It could not be read; `what` says why.
    Unknown,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Found => "found",
            Self::Missing => "missing",
            Self::Choose => "choose",
            Self::Unknown => "unknown",
        })
    }
}

/// Who fixes what is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FixBy {
    /// The person, before the steps that need it can run.
    Person,
    /// A step of `tenir onboard`, which the plan lists.
    Onboard,
}

/// A default the person may change, with the flag that changes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub flag: &'static str,
    pub default: String,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    /// Stable, such as `github.cli`: the plan's steps name the findings they need.
    pub id: &'static str,
    pub probe: Probe,
    pub status: Status,
    /// One line: what was found, or why it could not be read.
    pub what: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix_by: Option<FixBy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choice: Option<Choice>,
}

impl Finding {
    pub fn found(id: &'static str, probe: Probe, what: impl Into<String>) -> Self {
        Self {
            id,
            probe,
            status: Status::Found,
            what: what.into(),
            fix: None,
            fix_by: None,
            choice: None,
        }
    }

    /// Missing, and the person fixes it: the steps that need it wait.
    pub fn missing(
        id: &'static str,
        probe: Probe,
        what: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            status: Status::Missing,
            fix: Some(fix.into()),
            fix_by: Some(FixBy::Person),
            ..Self::found(id, probe, what)
        }
    }

    /// Missing, and a step of the plan makes it.
    pub fn made_by_a_step(
        id: &'static str,
        probe: Probe,
        what: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            fix_by: Some(FixBy::Onboard),
            ..Self::missing(id, probe, what, fix)
        }
    }

    pub fn choose(id: &'static str, probe: Probe, what: impl Into<String>, choice: Choice) -> Self {
        Self {
            status: Status::Choose,
            choice: Some(choice),
            ..Self::found(id, probe, what)
        }
    }

    pub fn unknown(id: &'static str, probe: Probe, what: impl Into<String>) -> Self {
        Self {
            status: Status::Unknown,
            ..Self::found(id, probe, what)
        }
    }

    /// The same, with a line on what happens next, for an `unknown`.
    pub fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    /// Whether the steps that need it must wait for the person.
    pub fn blocks(&self) -> bool {
        self.status == Status::Missing && self.fix_by == Some(FixBy::Person)
    }
}

/// `text` printed after `width` characters of its own line: each line after
/// the first starts under the first, so that a fix of several commands
/// reads as one.
pub fn hanging(text: &str, width: usize) -> String {
    text.replace('\n', &format!("\n{:width$}", ""))
}
