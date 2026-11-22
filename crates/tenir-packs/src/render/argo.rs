// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Argo CD's marks. Each object gets its step's sync wave, so that a sync on
//! an empty cluster applies the build's steps in order. A Job is deleted and
//! created again when its manifest changes, because its pod template cannot
//! change in place.

use serde_json::{Map, Value};

use super::Marks;

pub const SYNC_WAVE: &str = "argocd.argoproj.io/sync-wave";
pub const SYNC_OPTIONS: &str = "argocd.argoproj.io/sync-options";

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
