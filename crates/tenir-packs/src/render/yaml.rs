// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The YAML of generated files: read what a template produced, and write it
//! in one stable form, quoted as Kubernetes' YAML 1.1 reader expects.

use serde_json::{Map, Value};

/// A Kubernetes object.
pub(crate) type Object = Map<String, Value>;

/// The objects of a multi-document text. Empty documents are skipped.
pub(crate) fn documents(text: &str) -> Result<Vec<Object>, String> {
    let documents: Vec<Value> = serde_saphyr::from_multiple(text).map_err(|e| e.to_string())?;
    let mut objects = Vec::new();
    for (i, document) in documents.into_iter().enumerate() {
        let n = i + 1;
        match document {
            Value::Null => {}
            Value::Object(object) => {
                let text = |field: &str| object.get(field).and_then(Value::as_str);
                let name = object
                    .get("metadata")
                    .and_then(|m| m.get("name"))
                    .and_then(Value::as_str);
                if text("apiVersion").is_none() || text("kind").is_none() || name.is_none() {
                    return Err(format!(
                        "document {n} lacks apiVersion, kind or metadata.name"
                    ));
                }
                objects.push(object);
            }
            _ => return Err(format!("document {n} is not a Kubernetes object")),
        }
    }
    Ok(objects)
}

/// The objects as YAML documents after a header. A long line stays one line;
/// text with line breaks becomes a literal block.
pub(super) fn emit(header: &str, objects: &[Map<String, Value>]) -> Result<Vec<u8>, String> {
    let mut out = String::from(header);
    for object in objects {
        let options = serde_saphyr::ser_options! { folded_wrap_chars: usize::MAX };
        out.push_str("---\n");
        out.push_str(
            &serde_saphyr::to_string_with_options(object, options).map_err(|e| e.to_string())?,
        );
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_that_yaml_1_1_reads_as_other_types_stay_strings() {
        let tricky = [
            "on", "yes", "n", "off", "1.10", "0755", "null", "~", "true", "1e3", "12:30",
        ];
        let mut object = Map::new();
        object.insert("apiVersion".into(), "v1".into());
        object.insert("kind".into(), "ConfigMap".into());
        object.insert("metadata".into(), serde_json::json!({ "name": "x" }));
        object.insert(
            "data".into(),
            Value::Object(
                tricky
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (format!("k{i}"), Value::String((*s).to_owned())))
                    .collect(),
            ),
        );
        let text = String::from_utf8(emit("", std::slice::from_ref(&object)).unwrap()).unwrap();
        for s in tricky {
            assert!(
                !text
                    .lines()
                    .any(|l| l.trim_end().ends_with(&format!(": {s}"))),
                "{s} is written bare:\n{text}"
            );
        }
        assert_eq!(documents(&text).unwrap(), vec![object]);
    }

    #[test]
    fn a_long_line_stays_one_line_and_lines_become_a_block() {
        let image = format!("example.test/agent@sha256:{}", "a".repeat(64));
        let object = serde_json::json!({
            "apiVersion": "v1", "kind": "ConfigMap", "metadata": { "name": "x" },
            "data": { "image": image, "script": "set -e\necho ok\n" },
        });
        let Value::Object(object) = object else {
            unreachable!()
        };
        let text = String::from_utf8(emit("", std::slice::from_ref(&object)).unwrap()).unwrap();
        assert!(text.contains(&format!("image: {image}\n")), "{text}");
        assert!(
            text.contains("script: |\n    set -e\n    echo ok\n"),
            "{text}"
        );
        assert_eq!(documents(&text).unwrap(), vec![object]);
    }

    #[test]
    fn a_document_must_be_an_object_with_a_kind_and_a_name() {
        assert_eq!(
            documents("---\n---\n").unwrap(),
            Vec::<Map<String, Value>>::new()
        );
        assert_eq!(
            documents("- a\n").unwrap_err(),
            "document 1 is not a Kubernetes object"
        );
        assert_eq!(
            documents("apiVersion: v1\nkind: Namespace\n").unwrap_err(),
            "document 1 lacks apiVersion, kind or metadata.name"
        );
    }
}
