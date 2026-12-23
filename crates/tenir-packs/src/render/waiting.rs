// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The components that wait for their turn. A release moves components one
//! at a time, so until a component's own change the record still has it at
//! the version of the release before. This release renders only the versions
//! it pins, so such a component keeps the files the record already holds,
//! byte for byte.
//!
//! It is no way around the pins. What is kept is what the committed record
//! has, at the version that the committed record has and that the files
//! themselves name. A version that only the change names is refused, and so
//! is a change of the component's parameters or of its patches, which would
//! need a render.
//!
//! What only models need moves beside the rest of the platform, so a release
//! can come while one of these is in the middle of a change to a version that
//! this release does not pin. It keeps its files too, as long as the change
//! stays as the committed record has it: this release can end that change,
//! and cannot take its next step.

use std::collections::BTreeMap;

use tenir_record::patch::LocalPatch;
use tenir_record::platform::Component;
use tenir_record::{Name, RecordPath, Snapshot};

use super::{RenderError, system};
use crate::Index;
use crate::model::PackTree;

/// The files of every component that waits for its turn, by its name.
pub(super) type Waiting = BTreeMap<Name, BTreeMap<RecordPath, Vec<u8>>>;

/// The components of `record`'s platform that wait, with their files as
/// `committed` has them.
pub(super) fn waiting(
    record: &Snapshot,
    committed: &Snapshot,
    cluster: &Name,
    packs: &Index,
) -> Result<Waiting, Vec<RenderError>> {
    let mut waiting = Waiting::new();
    let mut errors = Vec::new();
    let components = record
        .platforms
        .get(cluster)
        .map(|p| p.components.as_slice())
        .unwrap_or_default();
    for component in components {
        let Some(files) = files(component, committed, cluster, packs) else {
            continue;
        };
        let (now, was) = (
            patches(record, cluster, component),
            patches(committed, cluster, component),
        );
        for (file, _) in now
            .iter()
            .filter(|p| !was.contains(p))
            .chain(was.iter().filter(|p| !now.contains(p)))
        {
            errors.push(RenderError::new(
                format!("platform/{cluster}/patches/{file}"),
                format!(
                    "changes {}, which is at {} and waits for its move to this release's version: until then this release renders nothing of it",
                    component.name, component.version
                ),
            ));
        }
        waiting.insert(component.name.clone(), files);
    }
    if errors.is_empty() {
        Ok(waiting)
    } else {
        Err(errors)
    }
}

/// The files of `component` when it waits: its version is not the one this
/// release pins, and `committed` has the same component, installed the same
/// way, in files of that version. No change of its own is under way, or, for
/// one that only models need, the same change to a version that this release
/// does not pin.
fn files(
    component: &Component,
    committed: &Snapshot,
    cluster: &Name,
    packs: &Index,
) -> Option<BTreeMap<RecordPath, Vec<u8>>> {
    let pack = packs.get(component.pack.as_str())?;
    let renders = system::rendering_version(component, pack);
    if renders == pack.pin.version()
        || pack.leaves_first(component)
        || (component.change.is_some() && pack.tree != PackTree::Serving)
    {
        return None;
    }
    let was = committed
        .platforms
        .get(cluster)?
        .component(component.name.as_str())?;
    let same = was.pack == component.pack
        && was.version == component.version
        && was.parameters == component.parameters
        && was.change == component.change;
    if !same {
        return None;
    }
    // An upgrade moves each file at its own step, so some may still be of the
    // version that it began from.
    let headers = [component.version.as_str(), renders]
        .map(|version| system::generated_by(component.pack.as_str(), version));
    let dir = pack.folder(cluster, &component.name);
    let files: BTreeMap<RecordPath, Vec<u8>> = committed
        .files
        .iter()
        .filter(|(path, _)| path.starts_with(&dir))
        .filter_map(|(path, bytes)| Some((RecordPath::parse(path).ok()?, bytes.clone())))
        .collect();
    let its_own = files.values().all(|bytes| {
        headers
            .iter()
            .any(|header| bytes.starts_with(header.as_bytes()))
    });
    (its_own && !files.is_empty()).then_some(files)
}

/// The local patches of a component's objects.
fn patches<'r>(
    record: &'r Snapshot,
    cluster: &Name,
    component: &Component,
) -> Vec<(String, &'r LocalPatch)> {
    record
        .patches
        .iter()
        .filter(|((c, _), patch)| {
            c == cluster
                && patch
                    .target()
                    .is_some_and(|t| t.component == component.name.as_str())
        })
        .map(|((_, file), patch)| (file.to_string(), patch))
        .collect()
}
