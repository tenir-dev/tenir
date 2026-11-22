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
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ChangeClass::WorkloadNewVersion => "workload-new-version",
            other => other.authority_class().map_or("", AuthorityClass::as_str),
        }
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
}
