// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the keeper does itself in a component change's steps, beside what
//! the GitOps engine applies: the actions a pack's steps name.

pub mod ax;

use tenir_packs::model::Action;
use tenir_record::platform::InChange;

/// What a step's action came to on this tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acted {
    Done(String),
    /// Not yet, and why.
    Waiting(String),
    Failed(String),
}

/// The action's name, as the pack writes it.
pub fn name(action: Action) -> &'static str {
    match action {
        Action::PauseRuns => "pause-runs",
        Action::WrapImages => "wrap-images",
        Action::ApplyObjects => "apply-objects",
        Action::ProveWorkloads => "prove-workloads",
        Action::SwitchTemplates => "switch-templates",
        Action::RemoveOld => "remove-old",
        Action::BackupDatabase => "backup-database",
        Action::RollPools => "roll-pools",
    }
}

/// What opening a step shows in what renders: the step that pauses runs
/// suspends the schedules, and the step that switches templates moves the
/// workloads to their wrapped images and resumes the schedules.
pub fn opening(change: &mut InChange, action: Option<Action>) {
    match action {
        Some(Action::PauseRuns) => change.paused = true,
        Some(Action::SwitchTemplates) => {
            change.switched = true;
            change.paused = false;
        }
        _ => {}
    }
}
