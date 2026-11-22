// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! JSON Schemas generated from the record types. The committed copies under
//! `schemas/` must equal what the types generate.

use schemars::{Schema, schema_for};

use crate::changelog::ChangelogEntry;
use crate::charter::Charter;
use crate::decision::Decision;
use crate::patch::LocalPatch;
use crate::platform::Platform;
use crate::scenario::Scenario;
use crate::workload::Workload;

/// Every record file's schema, by file name stem.
pub fn all() -> Vec<(&'static str, Schema)> {
    vec![
        ("charter", schema_for!(Charter)),
        ("workload", schema_for!(Workload)),
        ("scenario", schema_for!(Scenario)),
        ("decision", schema_for!(Decision)),
        ("changelog-entry", schema_for!(ChangelogEntry)),
        ("platform", schema_for!(Platform)),
        ("patch", schema_for!(LocalPatch)),
    ]
}

/// A schema as it is committed: pretty JSON with a final newline.
pub fn render(schema: &Schema) -> String {
    let mut text = serde_json::to_string_pretty(schema).expect("a schema is valid JSON");
    text.push('\n');
    text
}

/// Where each record file lives, by its schema's name.
fn place(name: &str) -> &'static str {
    match name {
        "charter" => "charter/<cluster>.yaml",
        "workload" => "workloads/<team>/<name>/workload.yaml",
        "scenario" => "workloads/<team>/<name>/scenarios/<scenario>/scenario.yaml",
        "decision" => "decisions/<id>.yaml",
        "changelog-entry" => "changelog/<cluster>/<id>.yaml",
        "platform" => "platform/<cluster>/platform.yaml",
        "patch" => "platform/<cluster>/patches/<file>.yaml",
        _ => "",
    }
}

fn type_of(value: &serde_json::Value) -> String {
    if let Some(reference) = value.get("$ref").and_then(|r| r.as_str()) {
        return format!("`{}`", reference.rsplit('/').next().unwrap_or(reference));
    }
    if let Some(values) = value.get("enum").and_then(|e| e.as_array()) {
        let names: Vec<String> = values
            .iter()
            .map(|v| {
                format!(
                    "`{}`",
                    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
                )
            })
            .collect();
        return names.join(" or ");
    }
    if let Some(constant) = value.get("const") {
        return format!(
            "`{}`",
            constant
                .as_str()
                .map_or_else(|| constant.to_string(), str::to_owned)
        );
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(options) = value.get(key).and_then(|o| o.as_array()) {
            let types: Vec<String> = options
                .iter()
                .map(type_of)
                .filter(|t| t != "null")
                .collect();
            return types.join(" or ");
        }
    }
    match value.get("type") {
        Some(serde_json::Value::String(kind)) if kind == "array" => {
            format!(
                "list of {}",
                value.get("items").map_or_else(|| "any".to_owned(), type_of)
            )
        }
        Some(serde_json::Value::String(kind)) if kind == "object" => {
            match value.get("additionalProperties") {
                Some(inner @ serde_json::Value::Object(_)) => format!("map of {}", type_of(inner)),
                _ => "object".to_owned(),
            }
        }
        Some(serde_json::Value::String(kind)) => kind.clone(),
        Some(serde_json::Value::Array(kinds)) => kinds
            .iter()
            .filter_map(|k| k.as_str())
            .filter(|k| *k != "null")
            .collect::<Vec<_>>()
            .join(" or "),
        _ => "any".to_owned(),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}

fn fields(out: &mut String, schema: &serde_json::Value) {
    let Some(properties) = schema.get("properties").and_then(|p| p.as_object()) else {
        return;
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|r| r.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    out.push_str("| Field | Type | Required | What it is |\n| --- | --- | --- | --- |\n");
    for (name, property) in properties {
        let description = property
            .get("description")
            .and_then(|d| d.as_str())
            .map(one_line)
            .unwrap_or_default();
        out.push_str(&format!(
            "| `{name}` | {} | {} | {description} |\n",
            type_of(property),
            if required.contains(&name.as_str()) {
                "yes"
            } else {
                "no"
            }
        ));
    }
}

/// The record's reference, as `docs/reference/record.md` holds it: every file, its
/// fields and the types they use, from the schemas.
pub fn reference() -> String {
    let mut out = String::from(
        "# The record\n\nGenerated from the schemas under `schemas/` by `cargo test -p tenir-record schema` with `TENIR_UPDATE_SCHEMAS=1`. Do not edit it by hand.\n",
    );
    for (name, schema) in all() {
        let value = serde_json::to_value(&schema).expect("a schema is JSON");
        out.push_str(&format!("\n## `{}`\n\n", place(name)));
        if let Some(description) = value.get("description").and_then(|d| d.as_str()) {
            out.push_str(&format!("{}\n\n", one_line(description)));
        }
        fields(&mut out, &value);
        if let Some(definitions) = value.get("$defs").and_then(|d| d.as_object()) {
            for (definition, schema) in definitions {
                out.push_str(&format!("\n### `{definition}`\n\n"));
                if let Some(description) = schema.get("description").and_then(|d| d.as_str()) {
                    out.push_str(&format!("{}\n\n", one_line(description)));
                }
                if schema.get("properties").is_some() {
                    fields(&mut out, schema);
                } else {
                    out.push_str(&format!("One of: {}.\n", type_of(schema)));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// With `TENIR_UPDATE_SCHEMAS=1`, writes the generated schemas instead
    /// of comparing them.
    #[test]
    fn committed_schemas_equal_the_generated_ones() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
        let update = std::env::var_os("TENIR_UPDATE_SCHEMAS").is_some();
        for (name, schema) in all() {
            let path = dir.join(format!("{name}.schema.json"));
            let generated = render(&schema);
            if update {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, generated).unwrap();
                continue;
            }
            let committed = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(
                committed == generated,
                "{} is out of date: run TENIR_UPDATE_SCHEMAS=1 cargo test -p tenir-record schema",
                path.display()
            );
        }
    }

    /// With `TENIR_UPDATE_SCHEMAS=1`, writes `docs/reference/record.md` instead of
    /// comparing it.
    #[test]
    fn the_committed_record_reference_is_the_generated_one() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference/record.md");
        let generated = reference();
        if std::env::var_os("TENIR_UPDATE_SCHEMAS").is_some() {
            std::fs::write(&path, generated).unwrap();
            return;
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            committed == generated,
            "{} is out of date: run TENIR_UPDATE_SCHEMAS=1 cargo test -p tenir-record schema",
            path.display()
        );
    }
}
