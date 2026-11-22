// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A local patch: a change to one generated object that ops approved, at
//! `platform/<cluster>/patches/<path>`. The renderer applies it on top of the
//! pack's output, so it survives every later render.
//!
//! ```yaml
//! target: ax/postgres              # <component>/<object>, or <component>/<kind>/<object>
//! reason: the default storage class is too slow for PostgreSQL
//! patch:
//!   - { op: replace, path: /spec/volumeClaimTemplates/0/spec/storageClassName, value: fast }
//! ```

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::name::Name;
use crate::parse::{Errors, FieldError, Validate};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalPatch {
    /// The component and the object: `<component>/<name>` or `<component>/<kind>/<name>`.
    pub target: String,
    /// Why ops approved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// JSON Patch operations, applied in order.
    pub patch: Vec<PatchOp>,
}

/// One JSON Patch operation (RFC 6902) on a JSON pointer (RFC 6901).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchOp {
    pub op: Op,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Add,
    Remove,
    Replace,
}

/// What a patch's target names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target<'a> {
    pub component: &'a str,
    pub kind: Option<&'a str>,
    pub name: &'a str,
}

impl LocalPatch {
    /// The target's parts, or `None` when it has the wrong shape.
    pub fn target(&self) -> Option<Target<'_>> {
        let parts: Vec<&str> = self.target.split('/').collect();
        if parts.iter().any(|p| p.trim().is_empty()) {
            return None;
        }
        match parts.as_slice() {
            [component, name] => Some(Target {
                component,
                kind: None,
                name,
            }),
            [component, kind, name] => Some(Target {
                component,
                kind: Some(kind),
                name,
            }),
            _ => None,
        }
    }
}

impl Validate for LocalPatch {
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Errors::default();
        match self.target() {
            None => errors.push(
                "target",
                format!(
                    "{:?} is not <component>/<object> or <component>/<kind>/<object>",
                    self.target
                ),
            ),
            Some(t) => {
                if let Err(e) = Name::new(t.component) {
                    errors.push("target", format!("the component: {e}"));
                }
            }
        }
        if self.patch.is_empty() {
            errors.push("patch", "has no operation");
        }
        for (i, op) in self.patch.iter().enumerate() {
            if !op.path.starts_with('/') {
                errors.push(
                    format!("patch[{i}].path"),
                    format!("{:?} is not a JSON pointer such as /spec/replicas", op.path),
                );
            }
            match (op.op, &op.value) {
                (Op::Add | Op::Replace, None) => {
                    errors.push(format!("patch[{i}].value"), "is missing");
                }
                (Op::Remove, Some(_)) => {
                    errors.push(format!("patch[{i}].value"), "a removal takes no value");
                }
                _ => {}
            }
        }
        errors.into_vec()
    }
}

#[cfg(test)]
mod tests {
    use crate::parse::from_yaml;

    use super::*;

    fn errors(text: &str) -> Vec<String> {
        match from_yaml::<LocalPatch>(text) {
            Ok(_) => Vec::new(),
            Err(errors) => errors.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn reads_a_patch() {
        let patch: LocalPatch = from_yaml(
            "target: ax/StatefulSet/ax-postgres\npatch:\n  - { op: replace, path: /spec/replicas, value: 2 }\n",
        )
        .expect("a valid patch");
        assert_eq!(
            patch.target(),
            Some(Target {
                component: "ax",
                kind: Some("StatefulSet"),
                name: "ax-postgres"
            })
        );
        assert_eq!(patch.patch[0].value, Some(serde_json::json!(2)));
    }

    #[test]
    fn a_patch_names_its_object_and_its_operations_fit() {
        assert_eq!(
            errors(
                "target: ax\npatch:\n  - { op: add, path: spec }\n  - { op: remove, path: /x, value: 1 }\n"
            ),
            [
                "target: \"ax\" is not <component>/<object> or <component>/<kind>/<object>",
                "patch[0].path: \"spec\" is not a JSON pointer such as /spec/replicas",
                "patch[0].value: is missing",
                "patch[1].value: a removal takes no value",
            ]
        );
        assert_eq!(
            errors("target: ax/postgres\npatch: []\n"),
            ["patch: has no operation"]
        );
    }
}
