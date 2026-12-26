// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The record: the files in a user's repository that hold the charter, the
//! workloads, the decisions, the changelog and the platform.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub mod actor;
pub mod agent;
pub mod changelog;
pub mod charter;
pub mod class;
pub mod decision;
pub mod layout;
pub mod model;
pub mod name;
pub mod parse;
pub mod patch;
pub mod platform;
pub mod scenario;
pub mod schema;
pub mod service;
pub mod snapshot;
pub mod traffic;
pub mod values;
pub mod workload;

pub use changelog::ChangelogEntry;
pub use charter::Charter;
pub use class::{ChangeClass, UndoKind};
pub use decision::{Crew, Decision};
pub use layout::{PathError, RecordPath, RelPath, Tree};
pub use name::{Id, Name, NameError};
pub use parse::{FieldError, Validate, from_yaml};
pub use patch::LocalPatch;
pub use platform::Platform;
pub use scenario::Scenario;
pub use snapshot::{RecordError, Snapshot};
pub use workload::{Completeness, Workload};

/// The version of every record file. A change to the shape of a file after
/// the first tagged release comes with a new version and a migration note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Version {
    #[serde(rename = "v1alpha1")]
    V1alpha1,
}
