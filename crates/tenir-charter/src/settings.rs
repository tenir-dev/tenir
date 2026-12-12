// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The change marker of a settings change. An upgrade moves its component
//! to another version, but for one marker the keeper writes: the worker
//! pool's settings change that pauses the schedules goes through the pool's
//! upgrade step at the version the pool is at. The record checks what it
//! can see of that marker, its entry and its paused schedules; which
//! component and which step may carry it needs the packs, and is judged
//! here.

use tenir_record::platform::Phase;
use tenir_record::snapshot::{RecordError, Snapshot};

use crate::classify::PackIndex;

/// The errors of `head` about markers that stay at their component's
/// version: each must be on a component whose pack's settings change pauses
/// the schedules, at the one step that change goes through.
pub fn settings_markers(head: &Snapshot, packs: &dyn PackIndex) -> Vec<RecordError> {
    let mut errors = Vec::new();
    for (cluster, platform) in &head.platforms {
        for (i, component) in platform.components.iter().enumerate() {
            let Some(change) = &component.change else {
                continue;
            };
            if change.phase != Phase::Upgrade
                || change.target.as_deref() != Some(component.version.as_str())
            {
                continue;
            }
            let message = match packs.settings_step(component.pack.as_str()) {
                None => format!(
                    "a change of {} stays at its version: only the worker pool's settings change does, and an upgrade of the {} pack moves it",
                    component.name, component.pack
                ),
                Some(step) if step != change.step => format!(
                    "the settings change of {} is at its step {}: it goes through the step {step} alone",
                    component.name, change.step
                ),
                Some(_) => continue,
            };
            errors.push(RecordError {
                path: format!("platform/{cluster}/platform.yaml"),
                field: format!("components[{i}].change"),
                message,
            });
        }
    }
    errors
}
