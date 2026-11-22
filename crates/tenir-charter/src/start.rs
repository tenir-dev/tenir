// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Where a change began. A revert is judged by being the tree of the commit
//! a change began from, so that commit is fixed when the change opens, to
//! the one it starts from, and never changes while the change is under way.

use tenir_record::snapshot::{RecordError, Snapshot};

/// The errors of `head` about where its changes began: a change that opens
/// names `base_commit`, the commit it starts from, and a change under way
/// keeps the one it had on the base.
pub fn starts(base: &Snapshot, head: &Snapshot, base_commit: &str) -> Vec<RecordError> {
    let mut errors = Vec::new();
    for (cluster, platform) in &head.platforms {
        let before = base.platforms.get(cluster);
        for (i, component) in platform.components.iter().enumerate() {
            let Some(change) = &component.change else {
                continue;
            };
            let under_way = before
                .and_then(|b| b.component(component.name.as_str()))
                .and_then(|b| b.change.as_ref());
            let message = match (under_way, &change.from) {
                (Some(was), from) if &was.from != from => Some(format!(
                    "changed while the change is under way: it stays {}, the commit the change began from",
                    was.from.as_deref().unwrap_or("unset")
                )),
                (None, Some(from)) if from != base_commit => Some(format!(
                    "names {from}, not {base_commit}, the commit the change begins from"
                )),
                _ => None,
            };
            if let Some(message) = message {
                errors.push(RecordError {
                    path: format!("platform/{cluster}/platform.yaml"),
                    field: format!("components[{i}].change.from"),
                    message,
                });
            }
        }
    }
    errors
}
