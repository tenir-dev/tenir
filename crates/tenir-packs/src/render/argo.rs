// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Argo CD's marks. Each object gets its step's sync wave, so that a sync on
//! an empty cluster applies the build's steps in order. A Job is deleted and
//! created again when its manifest changes, because its pod template cannot
//! change in place. An object whose kind a Job defines skips the dry run
//! while its definition is missing: Argo CD dry-runs every object when a
//! sync starts, before the Job of an earlier wave has run.

use serde_json::{Map, Value};

use super::Marks;

pub const SYNC_WAVE: &str = "argocd.argoproj.io/sync-wave";
pub const SYNC_OPTIONS: &str = "argocd.argoproj.io/sync-options";
/// What of an object Argo CD leaves as it finds it, as YAML with `jsonPointers`.
/// From 3.6 on, Argo CD reads it in the record's form of the object, so it holds
/// from the sync that brings it, and no longer than the record says it.
pub const IGNORE_DIFFERENCES: &str = "argocd.argoproj.io/ignore-differences";
pub const SKIP_DRY_RUN: &str = "SkipDryRunOnMissingResource=true";

#[derive(Debug, Clone, Copy, Default)]
pub struct ArgoCd;

impl Marks for ArgoCd {
    fn mark(&self, object: &mut Map<String, Value>, wave: u32) {
        let is_job = object.get("kind").and_then(Value::as_str) == Some("Job");
        let Some(Value::Object(metadata)) = object.get_mut("metadata") else {
            return;
        };
        let annotations = metadata
            .entry("annotations")
            .or_insert_with(|| Value::Object(Map::new()));
        if annotations.is_null() {
            *annotations = Value::Object(Map::new());
        }
        let Value::Object(annotations) = annotations else {
            return;
        };
        annotations.insert(SYNC_WAVE.into(), Value::String(wave.to_string()));
        if is_job {
            annotations
                .entry(SYNC_OPTIONS)
                .or_insert_with(|| Value::String("Force=true,Replace=true".into()));
        }
    }

    fn mark_defined_later(&self, object: &mut Map<String, Value>) {
        let Some(Value::Object(metadata)) = object.get_mut("metadata") else {
            return;
        };
        let annotations = metadata
            .entry("annotations")
            .or_insert_with(|| Value::Object(Map::new()));
        if annotations.is_null() {
            *annotations = Value::Object(Map::new());
        }
        let Value::Object(annotations) = annotations else {
            return;
        };
        let options = match annotations.get(SYNC_OPTIONS).and_then(Value::as_str) {
            Some(options) if options.split(',').any(|o| o.trim() == SKIP_DRY_RUN) => return,
            Some(options) if !options.trim().is_empty() => format!("{options},{SKIP_DRY_RUN}"),
            _ => SKIP_DRY_RUN.to_owned(),
        };
        annotations.insert(SYNC_OPTIONS.into(), Value::String(options));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn marked(value: Value, wave: u32) -> Value {
        let Value::Object(mut object) = value else {
            unreachable!()
        };
        ArgoCd.mark(&mut object, wave);
        Value::Object(object)
    }

    fn defined_later(value: Value) -> Value {
        let Value::Object(mut object) = value else {
            unreachable!()
        };
        ArgoCd.mark_defined_later(&mut object);
        Value::Object(object)
    }

    #[test]
    fn an_object_a_job_defines_skips_the_dry_run_and_keeps_its_options() {
        assert_eq!(
            defined_later(
                json!({ "apiVersion": "ate.dev/v1", "kind": "WorkerPool", "metadata": { "name": "p" } })
            ),
            json!({ "apiVersion": "ate.dev/v1", "kind": "WorkerPool", "metadata": { "name": "p", "annotations": {
                SYNC_OPTIONS: SKIP_DRY_RUN } } })
        );
        // Its own options stay, and a second mark adds nothing.
        let pool = defined_later(
            json!({ "kind": "WorkerPool", "metadata": { "name": "p", "annotations": {
            SYNC_OPTIONS: "Prune=false" } } }),
        );
        assert_eq!(
            pool["metadata"]["annotations"][SYNC_OPTIONS],
            json!(format!("Prune=false,{SKIP_DRY_RUN}"))
        );
        assert_eq!(defined_later(pool.clone()), pool);
        // The wave alone never skips it.
        assert_eq!(
            marked(
                json!({ "kind": "WorkerPool", "metadata": { "name": "p" } }),
                100
            ),
            json!({ "kind": "WorkerPool", "metadata": { "name": "p", "annotations": { SYNC_WAVE: "100" } } })
        );
    }

    #[test]
    fn every_object_gets_its_wave_and_a_job_is_replaced() {
        assert_eq!(
            marked(
                json!({ "kind": "Namespace", "metadata": { "name": "a", "annotations": null } }),
                0
            ),
            json!({ "kind": "Namespace", "metadata": { "name": "a", "annotations": { SYNC_WAVE: "0" } } })
        );
        assert_eq!(
            marked(json!({ "kind": "Job", "metadata": { "name": "j" } }), 101),
            json!({ "kind": "Job", "metadata": { "name": "j", "annotations": {
                SYNC_WAVE: "101", SYNC_OPTIONS: "Force=true,Replace=true" } } })
        );
    }
}
