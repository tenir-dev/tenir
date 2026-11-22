// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Fixture helpers shared by the record tests.
//!
//! An invalid fixture names each error it must produce on a line of its own:
//! `# expect: <field> | <part of the message>`, with `.` for the document.

// Each test binary compiles this module and uses only some of it.
#![allow(dead_code)]

use std::path::PathBuf;

use serde::de::DeserializeOwned;
use tenir_record::{FieldError, Validate, from_yaml};

pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/records")
}

/// The YAML files directly under `fixtures/records/<dir>`, sorted.
pub fn yaml_files(dir: &str) -> Vec<PathBuf> {
    let dir = fixtures_dir().join(dir);
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no fixtures in {}", dir.display());
    files
}

pub fn assert_all_load<T: DeserializeOwned + Validate>(dir: &str) -> Vec<(PathBuf, T)> {
    yaml_files(dir)
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap();
            match from_yaml::<T>(&text) {
                Ok(value) => (path, value),
                Err(errors) => panic!("{} should load: {errors:#?}", path.display()),
            }
        })
        .collect()
}

pub fn assert_all_fail_as_expected<T: DeserializeOwned + Validate + std::fmt::Debug>(dir: &str) {
    for path in yaml_files(dir) {
        let text = std::fs::read_to_string(&path).unwrap();
        let expected: Vec<(&str, &str)> = text
            .lines()
            .filter_map(|line| line.strip_prefix("# expect: "))
            .map(|e| {
                let (field, message) = e
                    .split_once(" | ")
                    .unwrap_or_else(|| panic!("{}: bad expect line {e:?}", path.display()));
                (if field == "." { "" } else { field }, message)
            })
            .collect();
        assert!(
            !expected.is_empty(),
            "{} has no `# expect:` line",
            path.display()
        );
        let errors: Vec<FieldError> = match from_yaml::<T>(&text) {
            Ok(value) => panic!("{} should fail, loaded {value:#?}", path.display()),
            Err(errors) => errors,
        };
        for (field, message) in expected {
            assert!(
                errors
                    .iter()
                    .any(|e| e.field == field && e.message.contains(message)),
                "{}: expected `{field}: …{message}…`, got:\n{}",
                path.display(),
                errors
                    .iter()
                    .map(|e| format!("  {e}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }
}
