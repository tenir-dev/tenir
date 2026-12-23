// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The class of a change and how it is undone. The charter's authority table
//! is keyed by the classes Tenir may be given authority over.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::charter::AuthorityClass;

/// What kind of change a change is. Every class but `workload-new-version`
/// has a row in the charter's authority table; a new version of a workload
/// is always the owner's to accept.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeClass {
    WorkloadSameVersion,
    WorkloadNewVersion,
    PlatformPatch,
    PlatformUpgrade,
    PlatformInstall,
    PlatformSwap,
    PlatformRemove,
    Reach,
    Allocation,
    Team,
    ModelClimb,
    ModelExpose,
}

impl ChangeClass {
    /// The row of the charter's authority table that governs this class.
    pub fn authority_class(self) -> Option<AuthorityClass> {
        Some(match self {
            ChangeClass::WorkloadSameVersion => AuthorityClass::WorkloadSameVersion,
            ChangeClass::WorkloadNewVersion => return None,
            ChangeClass::PlatformPatch => AuthorityClass::PlatformPatch,
            ChangeClass::PlatformUpgrade => AuthorityClass::PlatformUpgrade,
            ChangeClass::PlatformInstall => AuthorityClass::PlatformInstall,
            ChangeClass::PlatformSwap => AuthorityClass::PlatformSwap,
            ChangeClass::PlatformRemove => AuthorityClass::PlatformRemove,
            ChangeClass::Reach => AuthorityClass::Reach,
            ChangeClass::Allocation => AuthorityClass::Allocation,
            ChangeClass::Team => AuthorityClass::Team,
            ChangeClass::ModelClimb => AuthorityClass::ModelClimb,
            ChangeClass::ModelExpose => AuthorityClass::ModelExpose,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ChangeClass::WorkloadNewVersion => "workload-new-version",
            other => other.authority_class().map_or("", AuthorityClass::as_str),
        }
    }

    /// The class in the product's words, as the people who approve such a
    /// change read it: "a new team", never the charter's key.
    pub fn in_words(self) -> &'static str {
        match self {
            ChangeClass::WorkloadSameVersion => "a workload recreated or resized",
            ChangeClass::WorkloadNewVersion => "a new version of a workload",
            ChangeClass::PlatformPatch => "a patch release of a component",
            ChangeClass::PlatformUpgrade => "an upgrade of a component",
            ChangeClass::PlatformInstall => "the first install of a component",
            ChangeClass::PlatformSwap => "one component replacing another",
            ChangeClass::PlatformRemove => "the removal of a component",
            ChangeClass::Reach => "a new host or credential",
            ChangeClass::Allocation => "more than a team's share",
            ChangeClass::Team => "a new team",
            ChangeClass::ModelClimb => "a better way to run a model, proven",
            ChangeClass::ModelExpose => "a model reachable from outside the cluster",
        }
    }
}

impl std::str::FromStr for ChangeClass {
    type Err = String;

    /// The class that a key names, as the charter and the gate's report
    /// write it: `team`, `workload-new-version`.
    fn from_str(key: &str) -> Result<Self, Self::Err> {
        if key == ChangeClass::WorkloadNewVersion.as_str() {
            return Ok(ChangeClass::WorkloadNewVersion);
        }
        AuthorityClass::ALL
            .into_iter()
            .find(|class| class.as_str() == key)
            .map(ChangeClass::from)
            .ok_or_else(|| format!("{key:?} is no class of change"))
    }
}

impl From<AuthorityClass> for ChangeClass {
    fn from(class: AuthorityClass) -> Self {
        match class {
            AuthorityClass::WorkloadSameVersion => ChangeClass::WorkloadSameVersion,
            AuthorityClass::PlatformPatch => ChangeClass::PlatformPatch,
            AuthorityClass::PlatformUpgrade => ChangeClass::PlatformUpgrade,
            AuthorityClass::PlatformInstall => ChangeClass::PlatformInstall,
            AuthorityClass::PlatformSwap => ChangeClass::PlatformSwap,
            AuthorityClass::PlatformRemove => ChangeClass::PlatformRemove,
            AuthorityClass::Reach => ChangeClass::Reach,
            AuthorityClass::Allocation => ChangeClass::Allocation,
            AuthorityClass::Team => ChangeClass::Team,
            AuthorityClass::ModelClimb => ChangeClass::ModelClimb,
            AuthorityClass::ModelExpose => ChangeClass::ModelExpose,
        }
    }
}

impl fmt::Display for ChangeClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a change is undone, and so who may let Tenir make it alone.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum UndoKind {
    /// Reverting the commit restores the previous state.
    Revert,
    /// The previous state needs a backup, taken as an earlier step.
    Restore,
    /// The change cannot be undone. It always goes to ops.
    None,
}

impl fmt::Display for UndoKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            UndoKind::Revert => "revert",
            UndoKind::Restore => "restore",
            UndoKind::None => "none",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_authority_class_is_a_change_class_of_the_same_name() {
        for class in AuthorityClass::ALL {
            let change = ChangeClass::from(class);
            assert_eq!(change.authority_class(), Some(class));
            assert_eq!(change.as_str(), class.as_str());
        }
        assert_eq!(ChangeClass::WorkloadNewVersion.authority_class(), None);
        assert_eq!(
            ChangeClass::WorkloadNewVersion.to_string(),
            "workload-new-version"
        );
    }

    #[test]
    fn every_class_reads_back_from_its_key_and_has_words_of_its_own() {
        let mut every: Vec<ChangeClass> = AuthorityClass::ALL.map(ChangeClass::from).to_vec();
        every.push(ChangeClass::WorkloadNewVersion);
        let mut words: Vec<&str> = Vec::new();
        for class in every {
            assert_eq!(class.as_str().parse::<ChangeClass>(), Ok(class));
            assert!(!class.in_words().contains('-'), "{}", class.in_words());
            words.push(class.in_words());
        }
        let count = words.len();
        words.sort_unstable();
        words.dedup();
        assert_eq!(words.len(), count, "each class has words of its own");
        assert_eq!(ChangeClass::Team.in_words(), "a new team");
        assert!("authority".parse::<ChangeClass>().is_err());
    }
}
